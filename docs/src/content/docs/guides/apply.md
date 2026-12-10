---
title: Review and approve a NixOS rollout
description: Prepare a candidate rollout, inspect host impact, and choose what to activate.
---

## Prerequisites

Use an interactive terminal and a NixOS configuration. The chosen SSH user
needs to be root or able to run the privileged steps through `sudo -n`.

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

Review is followed by prepare. For supported targets, prepare copies the
candidate toplevel, runs `dry-activate`, and runs any configured check hook.
This happens before you approve activation.

## 2. Inspect impact and choose hosts

The TUI shows each host's impact, such as service restarts or a required
reboot. Press Space to toggle a host and `o` to cycle its action between
switch, boot and reboot. Review the order shown in the hint line. Press
`q` to leave before activation.

## 3. Start activation

Press `a` twice to start. Hosts run according to your
`scryRollout.<system>` policy when present. A failed host blocks hosts
that depend on it. During execution, the first Ctrl-C stops new hosts from
starting, and the second stops waiting.

See the [Colmena reference](../../reference/cli/scry-colmena/) and
[rollout policy specification](https://github.com/Zebradil/scry/blob/main/docs/spec.md#155-policy).
