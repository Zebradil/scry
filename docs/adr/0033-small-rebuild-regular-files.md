# Small rebuilds include regular files

Spec 7.4 restricted small rebuilds (same-version rebuilt or resized packages with one store path
per side, each at most 1 MiB `narSize`) to comparing `bin/` directories. Standalone store files
created with `pkgs.writeText` or `pkgs.writeScript` were only diffed when a followed tree linked
to them or a followed reference reached them within depth 2.

On a real NixOS fleet with nested Firecracker guest closures, a `pkgs.writeText` file
(`mirror.init.gradle`) changed inside the guest closure: it appeared in Packages as `[S]`
(resized) and was already in `packages.small_rebuilds`, but `references::follow` requested
`Take::Bin`, which skipped regular files. Because the host's `etc/` only referenced the guest's
wrapper directory (which has no `bin/`), followed references never reached it either.

## Decision

Small rebuilds now use `Take::Whole` and the same comparison rule as followed references:

- **Both regular files**: compared whole as `name`, dropping binary files when there is no
  referrer so small binary blobs in a closure do not add `[B]` noise to Files (they still appear
  in Packages).
- **Both directories**: `bin/` compared as `name/bin/script`, dropping binaries as before.
- **Deduplication against followed trees**: small rebuilds whose old and new store paths both
  appear as dereferenced `Entry::File` paths in the main followed trees (`old_tree`, `new_tree`)
  are skipped so `etc/` symlinks to single store files are never shown twice.
- **Deduplication against followed references at any depth**: unreferenced small-rebuild results
  (and depth-2 references followed from them) carry the originating small rebuild's `(old, new)`
  pair; if any followed reference rooted in the main trees reaches that pair at depth 1 or depth 2,
  the unreferenced copy is dropped so the change appears only under `referrer → …`.

`Take::Bin` is removed from `references::Take`, `fetch::SCRIPT` (`refs` mode) and `fixture::Host`.
No extra round trips are added; when a depth-2 followed reference is also a small rebuild, depth 1
fetches it once and depth 2 reuses the cached comparison.

## Considered options

- **Regular-file small rebuilds only when `size_delta != 0` (resized)**: avoids fetching
  same-size standalone files outside `etc/` on large bumps, but misses equal-length text edits
  (e.g. changing a port or flag). Standalone files are capped at 1 MiB and mostly a few KiB, and
  hash-only rebuilds collapse into `hash-only` churn automatically.
- **Recursing into nested NixOS toplevels**: would diff a guest's full `etc/`, packages and boot,
  but is much larger in scope and does not cover standalone `writeText` files referenced from
  non-NixOS wrapper derivations. `scry paths` already compares guest toplevels directly.
