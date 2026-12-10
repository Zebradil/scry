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
:::

Capture the exit status so a fail-fast shell can continue when scry finds changes:

```sh
status=0
scry flake --base main --format json --exit-code > report.json || status=$?
```

For a Colmena hive, use `scry colmena` with the same options. Try the command
on the fixture first:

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
| `1` | Changes, including configurations absent at base |
| `2` | A configuration failed, a fatal error ended the run, or the command was invalid |

A fatal or usage error can leave `report.json` empty.

See the [flake reference](../../reference/cli/scry-flake/) and
[Colmena reference](../../reference/cli/scry-colmena/).
