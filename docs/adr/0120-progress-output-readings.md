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

## Colour and bars

- **Colour** follows `render::color_enabled` with stderr in place of stdout, since the log goes
  to stderr: `--color always` colours a log written to a file, and `NO_COLOR` turns it off.
  Spec 15.10's "not a terminal: no colour" is the `auto` case.
- **Bars** need both colour and a terminal on stderr. A bar shows the host, the elapsed time and
  the current step. Elapsed time counts from the host's first step after `waiting`, so a host
  held back by its group does not look slow. A host's bar ends with its outcome; the `finished`
  event clears the bars after the summary, so what stays on screen is the log and the summary.
