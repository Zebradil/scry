# TUI approval: readings of the spec

Spec 15.7 leaves some cases of the approval view open. These readings fill them; the tests in
`src/tui/tests.rs` pin them.

## List

- **The impact replaces the review status** once both the review and prepare have ended: the row
  reads `fetching…` while the review runs, `preparing…` until prepare ends, then the impact. A
  prepare result that arrives before its review (the run drains both channels) waits for it,
  checkbox included. The index column of 8.4 stays, before the checkbox.
- **The list takes up to half the screen** in apply mode, not a third, so the class and most of
  the detail after it fit at common widths. A row cut at the pane edge still has its full detail
  in the Activation block.
- **The checkbox column** is blank for a host that cannot be selected and for one still
  preparing, `[ ]` for an unchecked host, `[x]` for a checked one. All gets a blank column.
- **After the class**, padded to the widest class shown: the reboot reasons for `reboot` and
  `reboot pending`; for `restarts`, the number of distinct units across the four lists (a
  systemd restart counting as `systemd`) and the critical units in parentheses, red. Reasons are
  named by their entries in 15.3 (`kernel`, `kernel-params`, …), an inhibitor as
  `switch-inhibitors (<key>)`. An offline or failed host's error shows only in the Activation
  block, where long lines wrap.
- **Class colours** (8.5 leaves them): `reboot` and `reboot pending` yellow, `offline` and
  `prepare failed` red, `unchanged` and `apply unsupported` dim.

## Activation block

- It sits between the configuration's header and its first section. Its rows are text rows:
  never folded, always kept by the filter.
- One labelled row each, labels aligned: `action` (with `, unchecked` when unchecked),
  `reasons`, `stop`, `restart`, `reload`, `start`, then each fact under its hook's name, one row
  per line of its text. A systemd restart is listed as `systemd` among the restarts. Critical
  units are red in `stop` and `restart` only, as 15.4 says. An offline or failed host shows its
  error, red.

## Keys

- **`o`** acts on the host selected in the list, from either pane, checked or not, and names the
  new action in the notice (`web-a: boot`), since the list shows the class, not the action. On All
  or a host that cannot be selected it does nothing.
- **Space** in the list on All or on a host that cannot be selected does nothing; it does not
  focus the detail pane as in review mode. Enter and `l` still do.
- **The cancelling key** after the first `a` only cancels; it does not also act, so a key pressed
  out of habit cannot quit or change the choice behind the confirm. Ctrl-C still quits. Arrivals
  and prepare results do not cancel.
- **The confirming `a` is a separate press**: an `a` less than 1 s after the one that armed
  re-arms (the timer restarts) instead of confirming, and key repeat events are dropped while
  armed. A held `a` arrives as a stream of presses on most terminals; its first repeat comes after
  the keyboard's initial repeat delay (about 0.4–0.7 s by default), the rest closer together, so
  every repeat re-arms. A pasted `aa` arrives as two presses at once and re-arms too. Limit: an
  initial repeat delay set above 1 s lets a held `a` confirm.
- `still preparing` is checked before `nothing to apply`, and holds until every selected
  configuration has both its review and its prepare result.
- **Prepare results**: a second result for a host is ignored, since each is sent once and a
  replacement would reset the operator's choice behind an armed confirm; a result for a name not
  selected is ignored.

## Hint line

- The summary comes first, then the key hints, dimmed, as far as they fit; a notice replaces the
  whole line. With no host checked it reads `apply 0 hosts`; `(N reboot)` is left out when no
  chosen host reboots; one host reads `1 host`.
- The preview is the scheduler's (`Schedule::preview` over the checked hosts, the policy and
  `--jobs`), recomputed on every draw.

## Entry point

`tui::approve` mirrors `tui::run`, with the prepare results as a second channel of
`(name, Impact)`, each sent once, beside the policy and `--jobs` (`tui::Apply`). The loop drains
configurations before prepare results. It returns `tui::Approved`: the review as `tui::run`
returns it, and the checked hosts with their actions, or `None` when the user quit or the quit
flag was set, also when the flag was set in the same poll as the confirming `a`. The run keeps the full impacts it sent (boot ID, failed units) for execution.

## Considered options

- **Bracketed paste to tell a pasted `aa` from typing**: crossterm then delivers a paste as one
  event, but the filter would need its own paste handling, and a held key would still confirm.

- **The action as its own list column**: the list is clamped to a third of the screen, and the
  class with its reasons is what the operator scans; the action shows in the Activation block,
  the notice and the summary's reboot count.
- **Letting the cancelling key act as well**: one key fewer, but `q` or Space right after an
  armed `a` would quit or change the choice the operator was about to confirm.
