# Apply mode with native activation, through passwordless sudo

Spec 14 put copying and activating out of scope, and user story 8 promises a preview that changes
nothing. An operator who reviews every fleet change in scry still rolled it out with a deploy tool
afterwards, by hand per group, because the fleet is not uniform: a Kubernetes group that must be
rolled one node at a time with a drain, a remote builder that must finish its builds first, hosts
that need a reboot and hosts that do not. colmena has no pre- or post-activation hooks, so it
cannot do this itself.

## Decision

scry gains `--apply` on `scry colmena` and `scry flake` (spec 15). Review stays the default and
stays read-only; writes happen only after the operator confirms in the TUI, apart from prepare's
copy.

**Native activation.** scry runs the steps every NixOS deployer runs underneath, itself:
`nix copy` to the target, `nix-env -p /nix/var/nix/profiles/system --set <toplevel>`,
`switch-to-configuration` through `systemd-run` (as `nixos-rebuild` does for a remote host, so a
dropped connection does not kill the switch), `systemctl reboot`. Sources stay inventory adapters
(name, toplevel, target, tags), and the toplevel activated is the reviewed one by construction.

**Policy as a flake output** (`scryRollout.<system>`) in the fleet repository: groups, `after`
edges, hooks, critical units, timeouts. Per system, because hooks run on the deployer and are
built for it. Hooks are executables named by string (`lib.getExe`), so they are pinned with the
flake and carry their runtime inputs; scry builds them from the string's context.

**Privilege.** The target user is commonly not root (colmena's `targetUser` with its default
`sudo` escalation). scry runs root steps through a wrapper that checks `id -u` on the machine and
otherwise runs `env LC_ALL=C sudo -n`, never prompting: a password requirement fails the host in
prepare. Root steps include `dry-activate`.

Facts this rests on, checked 2026-12-03 over SSH on five NixOS hosts of the author's fleet (Nix
2.35.6, NixOS unstable), target user in `wheel`:

| Check | Result |
|---|---|
| `sudo -n true` as the target user | succeeds on all five |
| `trusted-users` | `root @wheel`; `nix store info --store ssh-ng://<user>@<host>` from the deployer prints `Trusted: 1`, so `nix copy --no-check-sigs` needs no signatures |
| `switch-to-configuration dry-activate` as the target user | exit 1, `Error: switch-to-configuration must be run as the root user` |
| the same through `sudo -n` | exit 0; also prints `Not checking switch inhibitors (action = dry-activate)` and activation scripts' own dry-run lines (sops-nix: `sops-install-secrets: Imported … as age key …`) |

`switch-to-configuration-ng` checks `geteuid() == 0` before any action, `dry-activate` included,
and runs the `switchInhibitors` pre-switch check for `switch` only (nixpkgs
`nixos/modules/system/activation/switchable-system.nix`). So spec 15.3 skips unknown
`dry-activate` lines, and 15.4 reads an inhibitor change as a reboot reason.

## Considered options

- **A separate tool** reading `scry --format json`, with its own approval UI and executor:
  duplicates the TUI and keeps two views of one review.
- **scry plans, a separate executor runs** (`plan.json` pinning the toplevels): two tools for one
  workflow; pinned toplevels come with the chosen design too.
- **scry orders, the deployer activates** (`colmena apply --on <host>`, `deploy .#<host>` around
  scry's hooks): one apply adapter per source, the deployer re-evaluates (so the activated
  toplevel may not be the reviewed one), and `dry-activate` still needs scry's own copy.
- **Prompting for a sudo password**: clashes with parallel prepare and with the TUI owning the
  terminal.
- **A system-independent policy with shell-string hooks**: no build step, but hooks would depend
  on whatever is on the deployer's `PATH`.

## Consequences

- Spec 6.1's read-only rule and its `ssh-ng://` ban hold for review only; 15 lists the exceptions.
- Lost against deployers: colmena `deployment.keys` and deploy-rs magic rollback. Recovery after a
  failure is out of scope for now; a failure stops what depends on the host and is reported.
- nix-darwin and home-manager configurations stay review-only (`apply unsupported`).
- The command seam grows four capabilities for apply: environment variables for local commands
  (hooks, `nix copy`), output lines streamed while a hook runs, the connection's ssh options for
  `nix copy`'s own `ssh`, and a reset that drops a target's master after a reboot.
- The approval state (impact, actions, order preview) is a second input of the TUI beside the
  report, not part of it: ADR 0003 holds for review output, and `--apply` excludes `--format
  json`, so the report schema does not change.
- Prepare runs `dry-activate` as root before the operator confirms. It writes nothing by design,
  but activation scripts that support dry activation run their dry-run parts as root (sops-nix
  imports the host key as an age key; whether it also decrypts is unverified).
