---
title: Load shell completion
description: Register completion for a source-built scry binary.
---

The Nix package installs completion scripts. If you built scry yourself,
load the script for your current shell:

| Shell | Command |
| --- | --- |
| Bash | `source <(scry completions bash)` |
| Zsh | `source <(scry completions zsh)` |

In Fish, run:

```fish
scry completions fish | source
```

Completion can suggest flake configuration names after `REF#`, Colmena
tags for `--on`, and Git revisions for `--base`. These suggestions use the
source on the command line.

See the [`scry completions` reference](../../reference/cli/scry-completions/).
