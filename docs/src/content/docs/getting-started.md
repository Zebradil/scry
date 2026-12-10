---
title: Getting started
description: Build scry and review a synthetic Nix fleet without contacting a machine.
---

<img src="../demo.gif" alt="scry on the fixture fleet: completing --on, browsing web-a, filtering to a followed store reference" />

[Try the viewer in your browser](../demo/) to explore the same synthetic fleet in the TUI.

## 1. Build scry

From a checkout of [scry](https://github.com/Zebradil/scry) with Nix installed, run:

```sh
nix develop -c cargo build --release
```

## 2. Compare the web configurations

From the checkout, compare the fixture's working tree with its simulated `main` revision:

```sh
SCRY_FIXTURE=1 ./target/release/scry flake --on 'web-*' --base main --format text
```

The report starts with **Shared across configurations**. Look for the OpenSSL upgrade,
which scry shows once for both `web-a` and `web-b`. The report also shows
`web-c` as `not present at base`. Fixture mode runs without building a Nix
configuration or contacting a machine.

See the [`scry flake` reference](../reference/cli/scry-flake/) for selection and output options.
