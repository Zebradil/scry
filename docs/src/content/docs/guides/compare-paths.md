---
title: Compare existing toplevels
description: Compare two toplevels that already exist in one Nix store.
---

## 1. Choose the paths

Both paths must be in the store on the same machine. You can give scry
symlinks, such as the paths for the booted and current NixOS systems.
scry resolves them on the machine used for the comparison.

## 2. Compare them

:::caution[Unverified]
The example commands were not run against live NixOS systems. The target
comparison is covered by the repository's run tests.

On a NixOS machine, use:

```sh
scry paths /run/booted-system /run/current-system
```

To compare an older system profile with the current system on a remote
machine, give scry its SSH target and the paths on that machine:

```sh
scry paths --target root@web-a /nix/var/nix/profiles/system-41-link /run/current-system
```

:::

The first path is the old side, and the second is the new side.
See the [`scry paths` reference](../../reference/cli/scry-paths/).
