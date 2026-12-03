//! The execution log and per-host progress bars (spec 15.10), driven by [`Event`]s only.
//!
//! Each event is one log line `HH:MM:SS <host> <step> <message>`; run-level lines carry
//! [`RUN`] in the host column. With bars, the log scrolls above them through
//! `MultiProgress::println`; without, it is written as it comes. Readings: ADR 0120.

use std::collections::HashMap;
use std::ffi::OsStr;
use std::io::{self, IsTerminal, Write};
use std::time::Duration;

use indicatif::{MultiProgress, ProgressBar, ProgressStyle};
use unicode_width::UnicodeWidthStr;

use crate::apply::types::{Event, Outcome, Phase, Step};
use crate::cli;
use crate::render::text;
use crate::render::view::{Color, Kind, Node, Span, Style, escape};

/// Gives the wall-clock time as `HH:MM:SS`; swapped in tests.
pub type Clock = Box<dyn FnMut() -> String + Send>;

/// The host column of run-level lines; parentheses keep it apart from configuration names.
pub const RUN: &str = "(run)";

const HOST: Style = fg(Color::Cyan);
const RED: Style = fg(Color::Red);
const GREEN: Style = fg(Color::Green);
const YELLOW: Style = fg(Color::Yellow);

/// Bar templates; a waiting bar leaves the elapsed column (`00:00:00`) blank.
const WAITING: &str = "{prefix}          {wide_msg}";
const RUNNING: &str = "{prefix} {elapsed_precise} {wide_msg}";

fn bar_style(template: &str) -> ProgressStyle {
    ProgressStyle::with_template(template).expect("a valid template")
}

const fn fg(color: Color) -> Style {
    Style {
        color: Some(color),
        ..Style::PLAIN
    }
}

pub struct Progress<W> {
    out: W,
    color: bool,
    clock: Clock,
    bars: Option<Bars>,
    /// The host column's width: the widest chosen host or [`RUN`].
    width: usize,
    hosts: Vec<String>,
    outcomes: HashMap<String, Outcome>,
    /// `<phase> <hook>` and its error.
    failed_hooks: Vec<(String, String)>,
}

struct Bars {
    multi: MultiProgress,
    /// Each host's bar, and whether the host has left `waiting`.
    hosts: HashMap<String, (ProgressBar, bool)>,
}

impl Progress<io::Stderr> {
    /// The log on stderr, coloured per `render::color_enabled` for stderr; bars only when
    /// colour is on and stderr is a terminal indicatif can draw on.
    pub fn stderr(choice: cli::Color, no_color: Option<&OsStr>) -> Self {
        let terminal = io::stderr().is_terminal();
        let color = crate::render::color_enabled(choice, no_color, terminal);
        let progress = Self::new(io::stderr(), color, Box::new(local_clock));
        if color {
            progress.with_bars(MultiProgress::new())
        } else {
            progress
        }
    }
}

impl<W: Write> Progress<W> {
    /// The log alone, written to `out`.
    pub fn new(out: W, color: bool, clock: Clock) -> Self {
        Self {
            out,
            color,
            clock,
            bars: None,
            width: RUN.len(),
            hosts: Vec::new(),
            outcomes: HashMap::new(),
            failed_hooks: Vec::new(),
        }
    }

    /// Bars on `multi`, unless indicatif hides it (not a terminal, `TERM=dumb` or unset): its
    /// `println` would then drop the log.
    fn with_bars(mut self, multi: MultiProgress) -> Self {
        if !multi.is_hidden() {
            self.bars = Some(Bars {
                multi,
                hosts: HashMap::new(),
            });
        }
        self
    }

    pub fn event(&mut self, event: &Event) -> io::Result<()> {
        match event {
            Event::Started { hosts } => {
                self.hosts.clone_from(hosts);
                self.width = hosts
                    .iter()
                    .map(|h| escape(h).width())
                    .fold(RUN.len(), usize::max);
                if let Some(bars) = &mut self.bars {
                    let style = bar_style(WAITING);
                    for host in hosts {
                        let bar = bars.multi.add(ProgressBar::new_spinner());
                        bar.set_style(style.clone());
                        bar.set_prefix(render(self.color, host_spans(host, self.width)));
                        bar.set_message("waiting");
                        bars.hosts.insert(host.clone(), (bar, false));
                    }
                }
                let n = hosts.len();
                let s = if n == 1 { "" } else { "s" };
                self.log(None, format!("apply {n} host{s}"), Style::PLAIN)
            }
            Event::RunHook { phase, hook } => {
                self.log(None, hook_label(*phase, hook), Style::PLAIN)
            }
            Event::RunHookEnded { phase, hook, error } => match error {
                None => self.log(
                    None,
                    format!("{} ok", hook_label(*phase, hook)),
                    Style::PLAIN,
                ),
                Some(error) => {
                    let label = hook_label(*phase, hook);
                    let line = format!("{label} failed: {error}");
                    self.failed_hooks.push((label, error.clone()));
                    self.log(None, line, RED)
                }
            },
            Event::Step { host, step } => {
                let label = step_label(step);
                if let Some((bar, started)) = self.bars.as_mut().and_then(|b| b.hosts.get_mut(host))
                {
                    // Elapsed time counts, and ticks, from the host's first step after waiting.
                    if !*started && *step != Step::Waiting {
                        *started = true;
                        bar.set_style(bar_style(RUNNING));
                        bar.reset_elapsed();
                        bar.enable_steady_tick(Duration::from_secs(1));
                    }
                    bar.set_message(escape(&label));
                }
                self.log(Some(host), label, Style::PLAIN)
            }
            Event::Output { host, line } => {
                self.log(host.as_deref(), format!("  {line}"), Style::PLAIN)
            }
            Event::Ended { host, outcome } => {
                let (text, style) = outcome_text(outcome);
                // The outcome is in the log; dropping the bar keeps running hosts within the
                // screen height indicatif draws.
                if let Some(bars) = &mut self.bars
                    && let Some((bar, _)) = bars.hosts.remove(host)
                {
                    bar.finish_and_clear();
                    bars.multi.remove(&bar);
                }
                self.outcomes.insert(host.clone(), outcome.clone());
                self.log(Some(host), text, style)
            }
            Event::Stopping => self.log(None, "stopping: started hosts finish".into(), YELLOW),
            Event::Finished => {
                self.log(None, "finished".into(), Style::PLAIN)?;
                self.summary()?;
                // A bar left unfinished would keep ticking below the summary.
                if let Some(bars) = &mut self.bars {
                    for (bar, _) in bars.hosts.values() {
                        bar.finish_and_clear();
                    }
                    bars.hosts.clear();
                    bars.multi.clear()?;
                }
                Ok(())
            }
        }
    }

    /// Failed run-level hooks, then every chosen host in plan order, after a blank line.
    fn summary(&mut self) -> io::Result<()> {
        let mut rows: Vec<(String, String, Style)> = self
            .failed_hooks
            .iter()
            .map(|(label, error)| (label.clone(), format!("failed: {error}"), RED))
            .collect();
        for host in &self.hosts {
            // A host the executor never ended was cut off.
            let (text, style) =
                outcome_text(self.outcomes.get(host).unwrap_or(&Outcome::Interrupted));
            rows.push((host.clone(), text, style));
        }
        let width = rows
            .iter()
            .map(|(name, ..)| escape(name).width())
            .max()
            .unwrap_or(0);
        if !rows.is_empty() {
            self.emit(String::new())?;
        }
        for (name, text, style) in rows {
            let pad = width - escape(&name).width();
            let line = render(
                self.color,
                vec![
                    span(&name, Style::PLAIN),
                    span(&" ".repeat(pad + 2), Style::PLAIN),
                    span(&text, style),
                ],
            );
            self.emit(line)?;
        }
        Ok(())
    }

    fn log(&mut self, host: Option<&str>, message: String, style: Style) -> io::Result<()> {
        let mut spans = vec![span(&(self.clock)(), Style::DIM), span(" ", Style::PLAIN)];
        match host {
            Some(host) => spans.extend(host_spans(host, self.width)),
            None => {
                spans.push(span(RUN, Style::DIM));
                spans.push(span(&" ".repeat(self.width - RUN.len()), Style::PLAIN));
            }
        }
        spans.push(span(" ", Style::PLAIN));
        spans.push(span(&message, style));
        let line = render(self.color, spans);
        self.emit(line)
    }

    fn emit(&mut self, line: String) -> io::Result<()> {
        match &self.bars {
            Some(bars) => bars.multi.println(line),
            None => writeln!(self.out, "{line}"),
        }
    }
}

/// The local time of day, `--:--:--` when it cannot be read.
pub fn local_clock() -> String {
    match local_time() {
        Some(tm) => format!("{:02}:{:02}:{:02}", tm.tm_hour, tm.tm_min, tm.tm_sec),
        None => "--:--:--".into(),
    }
}

/// The local time, read through `localtime_r` since std has no time zones; `None` when it
/// cannot be read.
pub(crate) fn local_time() -> Option<libc::tm> {
    // SAFETY: `time` with a null pointer only returns; `localtime_r` writes into `tm` only.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        (!libc::localtime_r(&now, &mut tm).is_null()).then_some(tm)
    }
}

fn hook_label(phase: Phase, hook: &str) -> String {
    format!("{} {hook}", phase.as_str())
}

fn step_label(step: &Step) -> String {
    match step {
        Step::Waiting => "waiting".into(),
        Step::Hook { phase, hook } => hook_label(*phase, hook),
        Step::SetProfile => "set profile".into(),
        Step::Activate(action) => format!("activate {}", action.switch_action()),
        Step::Reboot => "reboot".into(),
        Step::WaitDown => "wait down".into(),
        Step::WaitUp => "wait up".into(),
        Step::Verify => "verify".into(),
    }
}

fn outcome_text(outcome: &Outcome) -> (String, Style) {
    match outcome {
        Outcome::Verified => ("verified".into(), GREEN),
        Outcome::Failed(reason) => (format!("failed: {reason}"), RED),
        Outcome::Blocked { by } => (format!("blocked by {by}"), YELLOW),
        Outcome::Interrupted => ("interrupted".into(), YELLOW),
    }
}

fn host_spans(host: &str, width: usize) -> Vec<Span> {
    let pad = width.saturating_sub(escape(host).width());
    vec![span(host, HOST), span(&" ".repeat(pad), Style::PLAIN)]
}

/// Text from hosts and hooks is escaped, as in text output, so it cannot reach the terminal
/// as control sequences.
fn span(text: &str, style: Style) -> Span {
    Span {
        text: escape(text),
        style,
    }
}

/// One line through text output's span writer, without its newline.
fn render(color: bool, spans: Vec<Span>) -> String {
    let node = Node {
        indent: 0,
        spans,
        kind: Kind::Text,
        children: Vec::new(),
    };
    let mut out = Vec::new();
    text::write_nodes(&[node], |_| false, color, &mut out).expect("writing to a Vec");
    out.pop();
    String::from_utf8(out).expect("spans are UTF-8")
}

#[cfg(test)]
mod tests {
    use insta::assert_snapshot;

    use super::*;
    use crate::apply::types::{Action, Phase};

    fn clock() -> Clock {
        let mut seconds = 12 * 3600;
        Box::new(move || {
            seconds += 1;
            format!(
                "{:02}:{:02}:{:02}",
                seconds / 3600,
                seconds / 60 % 60,
                seconds % 60
            )
        })
    }

    fn step(host: &str, step: Step) -> Event {
        Event::Step {
            host: host.into(),
            step,
        }
    }

    fn hook(host: &str, phase: Phase, hook: &str) -> Event {
        step(
            host,
            Step::Hook {
                phase,
                hook: hook.into(),
            },
        )
    }

    fn output(host: Option<&str>, line: &str) -> Event {
        Event::Output {
            host: host.map(Into::into),
            line: line.into(),
        }
    }

    fn ended(host: &str, outcome: Outcome) -> Event {
        Event::Ended {
            host: host.into(),
            outcome,
        }
    }

    /// A rolling reboot of a two-node group under a run-level lock, beside a plain switch; the
    /// second node fails to go down and blocks `web-b`, and the unlock fails.
    fn run() -> Vec<Event> {
        use Phase::*;
        vec![
            Event::Started {
                hosts: ["node-a", "node-b", "web-a", "web-b"]
                    .map(Into::into)
                    .to_vec(),
            },
            Event::RunHook {
                phase: Pre,
                hook: "lock".into(),
            },
            output(None, "lock acquired"),
            Event::RunHookEnded {
                phase: Pre,
                hook: "lock".into(),
                error: None,
            },
            hook("node-a", Pre, "drain"),
            step("node-b", Step::Waiting),
            step("web-b", Step::Waiting),
            output(Some("node-a"), "node/node-a cordoned"),
            step("web-a", Step::SetProfile),
            step("node-a", Step::SetProfile),
            step("web-a", Step::Activate(Action::Switch)),
            output(Some("web-a"), "\x1b[31mrestarting nginx.service"),
            step("node-a", Step::Activate(Action::Reboot)),
            step("node-a", Step::Reboot),
            step("web-a", Step::Verify),
            step("node-a", Step::WaitDown),
            ended("web-a", Outcome::Verified),
            step("node-a", Step::WaitUp),
            step("node-a", Step::Verify),
            hook("node-a", Post, "uncordon"),
            output(Some("node-a"), "node/node-a uncordoned"),
            ended("node-a", Outcome::Verified),
            hook("node-b", Pre, "drain"),
            step("node-b", Step::SetProfile),
            step("node-b", Step::Activate(Action::Reboot)),
            step("node-b", Step::Reboot),
            step("node-b", Step::WaitDown),
            ended(
                "node-b",
                Outcome::Failed("did not go down within 120 s".into()),
            ),
            ended(
                "web-b",
                Outcome::Blocked {
                    by: "node-b".into(),
                },
            ),
            Event::RunHook {
                phase: Post,
                hook: "unlock".into(),
            },
            output(None, "error: lock not held"),
            Event::RunHookEnded {
                phase: Post,
                hook: "unlock".into(),
                error: Some("`unlock` failed (exit 1): error: lock not held".into()),
            },
            Event::Finished,
        ]
    }

    fn log(color: bool) -> String {
        let mut out = Vec::new();
        let mut progress = Progress::new(&mut out, color, clock());
        for event in run() {
            progress.event(&event).unwrap();
        }
        String::from_utf8(out).unwrap().replace('\x1b', "\\e")
    }

    #[test]
    fn plain_log() {
        assert_snapshot!("log_plain", log(false));
    }

    #[test]
    fn coloured_log() {
        assert_snapshot!("log_colour", log(true));
    }

    #[test]
    fn interrupted_run() {
        let mut out = Vec::new();
        let mut progress = Progress::new(&mut out, false, clock());
        for event in [
            Event::Started {
                hosts: vec!["web-a".into(), "web-b".into()],
            },
            step("web-a", Step::Verify),
            Event::Stopping,
            ended("web-b", Outcome::Interrupted),
            Event::Finished,
        ] {
            progress.event(&event).unwrap();
        }
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("12:00:03 (run) stopping: started hosts finish\n"));
        assert!(out.ends_with("\nweb-a  interrupted\nweb-b  interrupted\n"));
    }

    #[test]
    fn empty_run_has_no_summary() {
        let mut out = Vec::new();
        let mut progress = Progress::new(&mut out, false, clock());
        progress
            .event(&Event::Started { hosts: Vec::new() })
            .unwrap();
        progress.event(&Event::Finished).unwrap();
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "12:00:01 (run) apply 0 hosts\n12:00:02 (run) finished\n"
        );
    }

    #[test]
    fn local_clock_reads_a_time() {
        let time = local_clock();
        assert_eq!(time.len(), 8);
        assert_ne!(time, "--:--:--");
    }

    /// A terminal indicatif draws on, recording what it writes.
    #[derive(Debug, Clone, Default)]
    struct Screen(std::sync::Arc<std::sync::Mutex<String>>);

    impl indicatif::TermLike for Screen {
        fn width(&self) -> u16 {
            80
        }
        fn move_cursor_up(&self, _: usize) -> io::Result<()> {
            Ok(())
        }
        fn move_cursor_down(&self, _: usize) -> io::Result<()> {
            Ok(())
        }
        fn move_cursor_right(&self, _: usize) -> io::Result<()> {
            Ok(())
        }
        fn move_cursor_left(&self, _: usize) -> io::Result<()> {
            Ok(())
        }
        fn write_line(&self, s: &str) -> io::Result<()> {
            self.write_str(&format!("{s}\n"))
        }
        fn write_str(&self, s: &str) -> io::Result<()> {
            self.0.lock().unwrap().push_str(s);
            Ok(())
        }
        fn clear_line(&self) -> io::Result<()> {
            Ok(())
        }
        fn flush(&self) -> io::Result<()> {
            Ok(())
        }
    }

    fn with_screen(screen: &Screen) -> Progress<io::Sink> {
        let target = indicatif::ProgressDrawTarget::term_like(Box::new(screen.clone()));
        Progress::new(io::sink(), true, clock()).with_bars(MultiProgress::with_draw_target(target))
    }

    #[test]
    fn hidden_terminal_keeps_the_log_without_bars() {
        let mut out = Vec::new();
        let hidden = MultiProgress::with_draw_target(indicatif::ProgressDrawTarget::hidden());
        let mut progress = Progress::new(&mut out, true, clock()).with_bars(hidden);
        assert!(progress.bars.is_none());
        for event in run() {
            progress.event(&event).unwrap();
        }
        drop(progress);
        assert_eq!(
            String::from_utf8(out).unwrap().replace('\x1b', "\\e"),
            log(true)
        );
    }

    #[test]
    fn bars_follow_hosts_and_the_log_goes_above() {
        let screen = Screen::default();
        let mut progress = with_screen(&screen);
        let events = run();
        let mut bars = Vec::new();
        for event in &events {
            progress.event(event).unwrap();
            let open = &progress.bars.as_ref().unwrap().hosts;
            if let Event::Started { hosts } = event {
                bars = hosts.iter().map(|h| open[h].0.clone()).collect();
                assert!(open.values().all(|(_, started)| !started));
            }
            // An ended host's bar is gone at once, blocked hosts included.
            if let Event::Ended { host, .. } = event {
                assert!(!open.contains_key(host));
            }
        }
        assert!(bars.iter().all(ProgressBar::is_finished));
        let screen = screen.0.lock().unwrap();
        assert!(screen.contains("12:00:33"));
        assert!(screen.contains("blocked by node-b"));
    }

    #[test]
    fn interrupted_bars_finish_with_the_run() {
        let screen = Screen::default();
        let mut progress = with_screen(&screen);
        progress
            .event(&Event::Started {
                hosts: vec!["web-a".into()],
            })
            .unwrap();
        progress.event(&step("web-a", Step::Verify)).unwrap();
        let bar = progress.bars.as_ref().unwrap().hosts["web-a"].0.clone();
        progress.event(&Event::Finished).unwrap();
        assert!(bar.is_finished());
        assert!(progress.bars.unwrap().hosts.is_empty());
    }
}
