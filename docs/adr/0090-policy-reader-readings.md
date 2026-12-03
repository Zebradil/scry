# The policy reader: readings of spec 15.5

Spec 15.5 names the commands and the checks; these readings fill what it leaves open.
`src/apply/policy.rs` pins them in its tests.

## Evaluation

- **The calls**, both on this machine: `nix --extra-experimental-features nix-command eval
  --impure --raw --expr builtins.currentSystem`, then `nix --extra-experimental-features
  'nix-command flakes' eval --json --no-write-lock-file <flake>#scryRollout.<system> --apply
  <transform>`. `--no-write-lock-file` as on every evaluation of a flake reference (ADR 0050).
- **The system** comes from `builtins.currentSystem`: it is the `system` setting, so it follows
  `--option system` and `nix.conf` as Nix's own default prefixes do. `--impure` holds for that
  call only; the policy itself evaluates purely. `nix config show system` would read the same
  setting but needs a Nix newer than ADR 0061's 2.13; whether this call runs on 2.13 is
  unverified (checked on 2.35.6 only).
- **The transform** walks only where hooks live: `hooks`, `groups.<group>.hooks` and
  `hosts.<configuration>.hooks`. A hook that is not a string (an attribute set, a path literal,
  a derivation) fails the evaluation with `policy <attribute path>: a hook must be a string, got
  <type>`; an attribute set shaped like the transform's output would otherwise pass as a hook.
  Any other value of the wrong type passes through, for the shape check to name.
- **Context**, checked with Determinate Nix 2.35.6: `"${./x.sh}"` gives `path = true`;
  `"${drv.dev}/bin/x"` gives `outputs = [ "dev" ]`; `drv.drvPath` gives `allOutputs = true`. A
  `path` entry becomes the store path itself: building it is a no-op, but its out-link roots it,
  so a collection during approval cannot remove a hook from the flake's source or from an input.
  An entry with both `allOutputs` and `outputs` gives `<drv>^*` and each `<drv>^<output>`;
  building both is harmless.
- **A missing output** is a failed evaluation with a stderr line that says `does not provide
  attribute` and ends in `'scryRollout.<system>'`, the last of the attribute paths Nix tried.
  Nix words a missing `scryRollout` and a missing `scryRollout.<system>` alike. It also words a
  `scryRollout` that is not an attribute set (`null`, `"x"`, `[ ]`) alike, so such a value reads
  as the default policy; telling them apart would take evaluating `<flake>#scryRollout` and
  picking the system inside the transform, a different command from 15.5's.
- **Prefixes**: without a leading dot, Nix first tries `packages.<system>.scryRollout.<system>`
  and `legacyPackages.<system>.…`, so a flake whose `legacyPackages` is a nixpkgs instance pays
  for evaluating its top level, and a `packages` that fails to evaluate makes a valid policy
  fatal. `<flake>#.scryRollout.<system>` skips the prefixes; whether Nix 2.13 accepts the
  leading dot is unverified, so the reader keeps the plain form.
- **The shape check** names the attribute path of what it refuses, in the policy's spelling,
  without serde's position in Nix's one-line output: ``policy groups.nodes.concurrency: invalid
  value: integer `-1`, expected usize``.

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

Its stderr is captured, unlike the build step's (4.4), so the build may run beside the toplevel
build or the review without writing over either; the caller announces the wait, as 4.4 asks of
captured waits. A failure reads `building the policy's hooks failed (exit N):` followed by the
last 20 lines of Nix's stderr: from Nix 2.35 the `error:` line only says `Cannot build '…drv'`,
and the reason and the build log's tail follow it.

The `.drv` files the evaluation wrote have no root until the build links their outputs. The run
calls the build right after the evaluation; a collection in between fails the build, which is
fatal, so nothing runs with a missing hook.

## Considered options

- **Inheriting the hook build's stderr**, as the build step does: progress stays visible, but the
  fatal error has no message of its own and the output interleaves with whatever runs beside it.
- **A generic walk** turning every string of the policy into a hook: shorter, but it would turn
  `criticalUnits` and `after` names into hooks too.
- **Rooting the `.drv` files** between evaluation and build (`nix-store --add-root`): one more
  command for a gap of seconds.
