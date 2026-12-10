---
title: Comparison modes
description: Understand where the old and new toplevels come from.
---

A **toplevel** is the root store path of a configuration's closure. A
configuration is a Colmena node or a flake entry for NixOS, nix-darwin or
home-manager. scry compares two **sides**, each with a toplevel and a
location.

| Source and mode | Old side | New side |
| --- | --- | --- |
| Colmena or flake in deployed mode | Current system on the configuration's machine | Candidate from the working tree |
| Colmena or flake in revision mode | Same configuration from the Git revision given to `--base` | Candidate from the working tree |
| Explicit paths | First path on the chosen machine | Second path on that same machine |

Deployed mode can read the old and new sides from different locations. For
example, a Colmena node with `deployment.buildOnTarget` places both on the
target, while a normal remote flake comparison reads the running system via
SSH and builds the candidate locally.

Revision mode uses local builds and contacts no fleet machine. When a
selected configuration exists on only one side, scry records that it is
missing on the other side instead of comparing two toplevels.

See the [source and side placement specification](https://github.com/Zebradil/scry/blob/main/docs/spec.md#42-sources).
