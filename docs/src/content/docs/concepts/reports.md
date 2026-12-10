---
title: Read a scry report
description: Understand which changes scry reports and how it groups them.
---

When two or more configurations have the same change, scry groups it with
their names at the top of text output, under **All** in the TUI, and in the
`shared` array in JSON. Each configuration's result still contains that change.

| Section | What it compares |
| --- | --- |
| Packages | Package versions, size, and membership of the closure. Same-version rebuilds with unchanged size are grouped. |
| Files | Content in trees such as `etc`, plus changed store references in those files. Symlinks that point outside the store are compared by their target text. |
| Boot | Kernel, initrd, kernel modules, kernel parameters and specialisations for NixOS. |

scry collapses hash-only and version-only file changes by default. For example,
a config that differs only in the store path of the same package can appear as
churn. Use `--expand-churn` to see these changes. Files larger than
`--max-file-size` can appear in the report without content.

The default `--format auto` uses the TUI on a terminal and text otherwise.
Use `--format json` for the structured report. The TUI lets you open a
file change and switch between inline and side-by-side views. The
[`scry flake` reference](../../reference/cli/scry-flake/) lists the display
controls, including `--color` and `--word-highlight`.

See the [report and output specification](https://github.com/Zebradil/scry/blob/main/docs/spec.md#8-report-and-outputs).
