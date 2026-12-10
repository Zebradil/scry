---
title: Review and approve a NixOS rollout
description: Prepare a candidate rollout, inspect host impact, and choose what to activate.
---

## Prerequisites

Use an interactive terminal and a NixOS configuration. The chosen SSH user
needs to be root or able to run the privileged steps through `sudo -n`.
For `nix copy`, the target's Nix daemon must trust that user or a key that
signed the paths being copied.

## 1. Start an apply review

Try approval with the simulated Colmena fleet in a terminal:

```sh
SCRY_FIXTURE=1 scry colmena --on '@web' --apply
```

:::caution[Unverified]
Live activation and remote privileges were not exercised. To use your own
hive, run `scry colmena --on '@web' --apply` with a tag for your nodes.
:::

A flake rollout uses `scry flake` with the same `--apply` flag.
Apply mode needs deployed mode and the TUI. It rejects `--base`,
`--exit-code`, and text or JSON output.

After a successful review of a changed NixOS configuration, prepare copies
the candidate toplevel if needed, runs `dry-activate`, and runs any configured
check hooks. For an unchanged NixOS configuration, prepare checks for a pending
reboot. This happens before you approve activation.

## 2. Inspect impact and choose hosts

The TUI shows each host's impact, such as service restarts or a required
reboot. In the host list, press Space to toggle an eligible host. Press `o`
to cycle through the host's available actions. Review the order shown in
the hint line. Press Ctrl-C to leave before activation.

## 3. Start activation

Once all hosts finish preparing and at least one host is selected, press `a`,
wait at least one second, and press `a` again to start. Hosts run according
to your `scryRollout.<system>` policy when present. A failed host blocks hosts
that depend on it. During execution, the first Ctrl-C stops new hosts from
starting, and the second stops waiting. Activation already handed to
`systemd-run` can continue on the host.

See the [Colmena reference](../../reference/cli/scry-colmena/) and
[rollout policy specification](https://github.com/Zebradil/scry/blob/main/docs/spec.md#155-policy).
