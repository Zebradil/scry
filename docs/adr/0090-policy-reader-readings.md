# The policy reader: readings of spec 15.5

Spec 15.5 names the commands and the checks; these readings fill what it leaves open.
`src/apply/policy.rs` pins them in its tests.

## Evaluation

- **The calls**, both on this machine: `nix --extra-experimental-features nix-command config show
  system`, then `nix --extra-experimental-features 'nix-command flakes' eval --json
  --no-write-lock-file <flake>#scryRollout.<system> --apply <transform>`. `--no-write-lock-file`
  as on every evaluation of a flake reference (ADR 0050).
- **Nix version**: `nix config show <name>` is newer than the Nix 2.13 that ADR 0061 supports on
  this machine (the rename from `nix show-config` came around Nix 2.20; unverified). Only apply
  mode reads the policy, so review keeps ADR 0061's floor.
- **The transform** walks only where hooks live: `hooks`, `groups.<group>.hooks` and
  `hosts.<configuration>.hooks`. A value of the wrong type there passes through untouched, so the
  shape check (`apply::types::Policy`, unknown attributes refused) reports it rather than a Nix
  type error. A context entry with both `allOutputs` and `outputs` gives `<drv>^*` and each
  `<drv>^<output>`; building both is harmless.
- **Context shapes**, checked with Determinate Nix 2.35.6: `"${./x.sh}"` gives `path = true`
  (nothing to build); `"${drv.dev}/bin/x"` gives `outputs = [ "dev" ]`; `drv.drvPath` gives
  `allOutputs = true`. The evaluation writes the `.drv` files, so the hook build needs no second
  evaluation.
- **A missing output** is a failed evaluation whose stderr says `does not provide attribute`, as
  for the flake listing (ADR 0051). Nix words a missing `scryRollout` and a missing
  `scryRollout.<system>` alike, listing `packages.<system>.scryRollout.<system>`,
  `legacyPackages.…` and `scryRollout.<system>`.

## Validation

- The first failing check is reported, in this order: run-level `check` hooks, run-level
  timeouts; per group, by name: a configuration of that name, `concurrency`, timeouts, each
  member (no configuration, listed twice, in an earlier group); per `hosts` key: no
  configuration, timeouts; `after` names, key before values; the start graph.
- Messages start with `policy <attribute path>:`, the path in the policy's own spelling
  (`groups.nodes.timeouts.rebootUp`), then the offender: `policy groups.nodes.members: node-x is
  no configuration`.
- **A cycle** is the first one a depth-first walk finds, starting from names in order, printed
  as its hosts in start order with the first repeated: `policy: the start graph has a cycle:
  node-a → node-b → node-a`. A host after itself is a cycle of one, which is what
  `after.<member> = [ "<its group>" ]` makes.

## Hook build

One `nix --extra-experimental-features nix-command build --out-link <run temp dir>/hooks
<installable>…`, each installable once, without `--keep-going` since any failure is fatal. No
installable, no command.

Its stderr is captured, unlike the build step's (4.4): the fatal error then carries Nix's
`error:` line (``building the policy's hooks: `nix` failed (exit 1): error: builder for …``), and
the build may run beside the toplevel build or the review without writing over either. The cost
is no progress on screen; hooks are small scripts, usually substituted.

## Considered options

- **Inheriting the hook build's stderr**, as the build step does: progress stays visible, but the
  fatal error has no message of its own and the output interleaves with whatever runs beside it.
- **A generic walk** turning every string of the policy into a hook: shorter, but it would turn
  `criticalUnits` and `after` names into hooks too.
- **`builtins.currentSystem`** inside the evaluation instead of `nix config show`: a flake
  evaluates purely, so it would need `--impure`.
