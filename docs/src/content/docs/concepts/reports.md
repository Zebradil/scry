---
title: Read a scry report
description: Understand which changes scry reports and how it groups them.
---

A report contains results for each selected configuration and a section
for changes shared by two or more configurations.

| Section | What it compares |
| --- | --- |
| Packages | Package versions, size, and membership of the closure. Same-version rebuilds with unchanged size are grouped. |
| Files | Content in the followed trees and changed store references in those files. Symlinks outside the store are compared by their target text. |
| Boot | Kernel, initrd, kernel modules, kernel parameters and specialisations for NixOS. |

scry collapses hash-only and version-only file changes by default.
`--expand-churn` expands them. Files larger than `--max-file-size` can
appear in the report without content. `--timeout` and `--jobs` control how
long scry fetches each configuration and how many it fetches at once.
`--eval-jobs` controls parallel Nix or Colmena evaluations.

The default `--format auto` uses the TUI on a terminal and text otherwise.
Use `--format json` for the structured report. The TUI lets you open a
file change and switch between inline and side-by-side views. The
[`scry flake` reference](../../reference/cli/scry-flake/) lists the display
controls, including `--color` and `--word-highlight`.

See the [report and output specification](https://github.com/Zebradil/scry/blob/main/docs/spec.md#8-report-and-outputs).
