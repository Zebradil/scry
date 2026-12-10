---
title: Load shell completion
description: Register completion for a source-built scry binary.
---

The Nix package installs completion scripts. If you built scry yourself,
load the script for your current shell:

In Bash, run:

```bash
source <(scry completions bash)
```

In Zsh, run `autoload -Uz compinit && compinit` if completion is uninitialized,
then run:

```zsh
source <(scry completions zsh)
```

In Fish, run:

```fish
scry completions fish | source
```

Completion can suggest flake configuration names after `REF#`, Colmena
tags for `--on`, and Git revisions for `--base`. These suggestions use the
source on the command line.

See the [`scry completions` reference](../../reference/cli/scry-completions/).
