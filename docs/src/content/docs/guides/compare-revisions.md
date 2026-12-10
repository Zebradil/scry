---
title: Compare revisions in CI
description: Produce a JSON review of a working tree against a Git revision.
---

## 1. Make the base revision available

Run from the fleet checkout. Make sure the job's clone contains the base
revision you pass to `--base`. Revision mode builds both sides locally and
compares them without contacting fleet machines.

## 2. Write the report

:::caution[Unverified]
A live build depends on your CI checkout and its Nix configuration.
Run `scry flake --base main --format json --exit-code > report.json` for a flake,
or use `scry colmena` with the same options for a Colmena hive.
:::

Try the command on the fixture first:

```sh
SCRY_FIXTURE=1 scry flake --base main --on 'web-*' --format json --exit-code > report.json
```

The fixture command writes a report and exits with status `1`. Read the
`configurations` array for per-configuration results and the `shared` array
for changes reported once across configurations.

## 3. Handle the exit code

| Status | Meaning with `--exit-code` |
| --- | --- |
| `0` | No changes |
| `1` | Changes |
| `2` | A configuration failed or the command was invalid |

Capture the status before a fail-fast shell exits if your CI job needs to
publish the report when it finds changes.

See the [flake reference](../../reference/cli/scry-flake/) and
[Colmena reference](../../reference/cli/scry-colmena/).
