---
title: Review a deployed fleet
description: Compare the running configurations with a candidate from your working tree.
---

## Prerequisites

Use the repository that defines the Colmena hive or flake. For remote
configurations, the review needs SSH access. A Colmena review also needs
`colmena` on your `PATH`.

## 1. Select the configurations

For a Colmena hive, select nodes by name or by tag. For a flake, use
`--on` to match configuration names or `REF#name` to select one.

:::caution[Unverified]
Live SSH and builds were not exercised. Selection was checked against the
synthetic fleet.

```sh
scry colmena --on '@web'
scry flake '.#web-a'
```

:::

A comma-separated `--on` list can mix whole-name patterns. Quote patterns
containing `*` or `?` so the shell passes them to scry. A pattern with no
matches is an error.

## 2. Check targets and builds

Colmena uses each node's `deployment.targetUser` and `deployment.targetHost`.
A null target host means the node is local. For a flake, scry selects this
machine's configurations by default. When you select a remote configuration,
scry uses its name as an SSH destination, including any matching SSH config.
Use `--target NAME=TARGET` to override that destination.

Use `--no-build` when the required toplevels already exist on their respective
machines. Colmena normally honors each node's `deployment.buildOnTarget`.
Its `--build-on-target` flag builds every selected node on its target and
requires each selected node to have a target host.

See the [Colmena reference](../../reference/cli/scry-colmena/) and
[flake reference](../../reference/cli/scry-flake/).
