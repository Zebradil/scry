# Progress output: readings of the spec

Spec 15.10 leaves some details of the execution log and its progress bars open. These readings
fill them; the snapshot tests in `src/apply/progress.rs` pin them.

## Log lines

- **Run-level lines** (the start, run-level hooks and their output, `stopping`, the end) carry
  `(run)` in the host column, dimmed: the line format keeps one shape, and the parentheses keep
  it apart from configuration names. Every line but the summary has a timestamp.
- **The host column** is padded to the widest chosen host (or `(run)`), so steps line up when
  hosts interleave. All hosts share one colour, cyan: red, green and yellow mean outcomes, and
  the palette of `render::view::Color` has no further colour that reads well on light and dark
  terminals.
- **Steps** read `waiting`, `<phase> <hook>`, `set profile`, `activate <switch|boot>`,
  `reboot`, `wait down`, `wait up` and `verify`; the step is logged when it starts. A host's
  end reads `verified` (green), `failed: <reason>` (red), `blocked by <host or hook>` or
  `interrupted` (both yellow). A run-level hook's end reads `<phase> <hook> ok`, or
  `<phase> <hook> failed: <error>` in red.
- **Hook output** keeps its timestamp and host, since lines of hosts running side by side
  interleave; "indented under it" is two spaces in the step column. Output lines and messages
  are escaped as in text output (ADR 0020), so a hook cannot send control sequences to the
  terminal.
- **The start** is logged as `apply N hosts`, matching the approval hint line (15.7).
- **The summary** follows a blank line after the `finished` line, without timestamps: failed
  run-level hooks as `<phase> <hook>`, then every chosen host in plan order, names padded to one
  column. A host the executor never ended reads `interrupted`.

## Bars

- **A terminal indicatif cannot draw on** (`TERM=dumb` or unset) hides its `MultiProgress`, whose
  `println` then drops the log: such a terminal gets the log alone.
- **A bar** shows the host, the elapsed time as `HH:MM:SS` and the current step. A waiting bar
  shows no time and does not tick; time counts from the host's first step after `waiting`, so a
  host held back by its group does not look slow.
- **An ended host's bar is removed**: its outcome is in the log, and indicatif draws no more bars
  than the screen is tall, so finished bars would push running ones out of sight. `finished`
  ends every bar left, then the summary and the log stay on screen.
