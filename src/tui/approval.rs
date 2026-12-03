//! Apply mode's approval state (spec 15.7): each host's impact, checkbox and action, kept beside
//! the report (ADR 0080), and what the list, the Activation block and the hint line show of it.
//! Readings of the spec: ADR 0140.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;

use crate::apply::schedule::Schedule;
use crate::apply::types::{Action, Class, Impact, Policy, Prepared, Preview, RebootReason, Stage};
use crate::render::view::{self, Color, Kind, Node, Span, Style};

pub struct Approval {
    policy: Policy,
    jobs: NonZeroUsize,
    /// Prepare results by configuration name.
    hosts: BTreeMap<String, Host>,
    /// The first `a` was pressed: the next key confirms or cancels.
    pub armed: bool,
    /// The second `a` was pressed.
    pub confirmed: bool,
}

pub struct Host {
    pub impact: Impact,
    pub checked: bool,
    /// `None` for a host that cannot be selected.
    pub action: Option<Action>,
}

impl Approval {
    pub fn new(policy: Policy, jobs: NonZeroUsize) -> Self {
        Self {
            policy,
            jobs,
            hosts: BTreeMap::new(),
            armed: false,
            confirmed: false,
        }
    }

    /// Prepare ended for `name`: its default checkbox and action (spec 15.4).
    pub fn prepared(&mut self, name: String, impact: Impact) {
        let action = impact.actions().first().copied();
        let host = Host {
            impact,
            checked: action.is_some(),
            action,
        };
        self.hosts.insert(name, host);
    }

    /// `None` while preparing.
    pub fn host(&self, name: &str) -> Option<&Host> {
        self.hosts.get(name)
    }

    /// Space: no effect on a host that cannot be selected or is still preparing.
    pub fn toggle(&mut self, name: &str) {
        if let Some(host) = self.hosts.get_mut(name).filter(|h| h.action.is_some()) {
            host.checked = !host.checked;
        }
    }

    /// `o`: the next action the host offers, after the last one the first; `None` when it
    /// offers none.
    pub fn cycle(&mut self, name: &str) -> Option<Action> {
        let host = self.hosts.get_mut(name)?;
        let actions = host.impact.actions();
        let at = actions.iter().position(|&a| Some(a) == host.action)?;
        host.action = Some(actions[(at + 1) % actions.len()]);
        host.action
    }

    /// The checked hosts with their actions, in name order.
    pub fn chosen(&self) -> Vec<(String, Action)> {
        self.hosts
            .iter()
            .filter(|(_, h)| h.checked)
            .filter_map(|(name, h)| Some((name.clone(), h.action?)))
            .collect()
    }

    /// The hint line's summary: `apply 6 hosts (3 reboot): <preview>`.
    pub fn summary(&self) -> String {
        let chosen = self.chosen();
        let hosts = if chosen.len() == 1 { "host" } else { "hosts" };
        let mut line = format!("apply {} {hosts}", chosen.len());
        let reboots = chosen.iter().filter(|(_, a)| *a == Action::Reboot).count();
        if reboots > 0 {
            line += &format!(" ({reboots} reboot)");
        }
        if !chosen.is_empty() {
            let names = chosen.iter().map(|(n, _)| n.as_str());
            let preview = Schedule::new(&self.policy, names, self.jobs).preview();
            line += &format!(": {}", preview_line(&preview));
        }
        view::escape(&line)
    }
}

/// Lanes joined by ` ‖ `, layers by ` → `, stages of a layer by ` + ` in parentheses when there
/// are several (spec 15.7).
pub fn preview_line(preview: &Preview) -> String {
    let stage = |s: &Stage| {
        let sep = if s.group.is_some() && s.concurrency == 1 {
            " → "
        } else {
            ", "
        };
        s.hosts.join(sep)
    };
    let layer = |stages: &Vec<Stage>| {
        let joined = stages.iter().map(stage).collect::<Vec<_>>().join(" + ");
        if stages.len() > 1 {
            format!("({joined})")
        } else {
            joined
        }
    };
    preview
        .lanes
        .iter()
        .map(|lane| lane.layers.iter().map(layer).collect::<Vec<_>>().join(" → "))
        .collect::<Vec<_>>()
        .join(" ‖ ")
}

/// The list's checkbox column: blank for a host that cannot be selected or is preparing.
pub fn checkbox(host: Option<&Host>) -> &'static str {
    match host {
        Some(h) if h.action.is_some() && h.checked => "[x] ",
        Some(h) if h.action.is_some() => "[ ] ",
        _ => "    ",
    }
}

/// The list's status column once prepare has ended: the class, then the reboot reasons or the
/// unit count with the critical units (spec 15.7).
pub fn status(impact: &Impact) -> Vec<Span> {
    let mut spans = vec![class(impact.class())];
    if let Impact::Prepared(p) = impact {
        if !p.reboot.is_empty() {
            spans.push(plain(format!(" {}", reasons(&p.reboot))));
        } else if !p.pending && !p.units.is_empty() {
            let n = units(p).len();
            let s = if n == 1 { "" } else { "s" };
            spans.push(plain(format!(" {n} unit{s}")));
            if !p.critical.is_empty() {
                spans.push(plain(" ("));
                spans.push(span(p.critical.join(", "), RED));
                spans.push(plain(")"));
            }
        }
    }
    spans
}

/// The Activation block of the detail pane (spec 15.7), `preparing…` while preparing.
pub fn activation(host: Option<&Host>) -> Node {
    let mut header = vec![span("Activation", BOLD), plain("  ")];
    let Some(host) = host else {
        header.push(span("preparing…", DIM));
        return node(0, header, Vec::new());
    };
    header.push(class(host.impact.class()));
    let mut rows = Vec::new();
    match &host.impact {
        Impact::Prepared(p) => {
            if let Some(action) = host.action {
                let mut spans = vec![plain(format!("action  {}", action_name(action)))];
                if !host.checked {
                    spans.push(span(", unchecked", DIM));
                }
                rows.push(node(2, spans, Vec::new()));
            }
            if !p.reboot.is_empty() {
                let text = format!("reboot reasons  {}", reasons(&p.reboot));
                rows.push(node(2, vec![plain(text)], Vec::new()));
            }
            rows.extend(unit_rows(p));
            for fact in &p.facts {
                for (i, line) in fact.text.lines().enumerate() {
                    let text = if i == 0 {
                        format!("{}  {line}", fact.hook)
                    } else {
                        format!("{:w$}  {line}", "", w = fact.hook.chars().count())
                    };
                    rows.push(node(2, vec![plain(text)], Vec::new()));
                }
            }
        }
        Impact::Offline(error) | Impact::PrepareFailed(error) => {
            rows.extend(
                error
                    .lines()
                    .map(|l| node(2, vec![span(l, RED)], Vec::new())),
            );
        }
        Impact::Unchanged | Impact::Unsupported(_) => {}
    }
    node(0, header, rows)
}

/// One row per verb with units, critical ones red; a systemd restart is listed as `systemd`
/// among the restarts.
fn unit_rows(p: &Prepared) -> Vec<Node> {
    let systemd = p.units.systemd_restart.then(|| "systemd".to_owned());
    let lists = [
        ("stop", p.units.stop.clone()),
        ("restart", p.units.restart.iter().cloned().chain(systemd).collect()),
        ("reload", p.units.reload.clone()),
        ("start", p.units.start.clone()),
    ];
    let width = lists.iter().map(|(verb, _)| verb.len()).max().unwrap_or(0);
    lists
        .into_iter()
        .filter(|(_, units)| !units.is_empty())
        .map(|(verb, units)| {
            let mut spans = vec![plain(format!("{verb:width$}  "))];
            for (i, unit) in units.iter().enumerate() {
                if i > 0 {
                    spans.push(plain(", "));
                }
                let critical = p.critical.contains(unit) && verb != "reload" && verb != "start";
                spans.push(span(unit, if critical { RED } else { PLAIN }));
            }
            node(2, spans, Vec::new())
        })
        .collect()
}

/// Distinct units across the lists, a systemd restart as `systemd`.
fn units(p: &Prepared) -> BTreeSet<&str> {
    let u = &p.units;
    let systemd = u.systemd_restart.then_some("systemd");
    [&u.stop, &u.restart, &u.reload, &u.start]
        .into_iter()
        .flatten()
        .map(String::as_str)
        .chain(systemd)
        .collect()
}

/// The entry names of spec 15.3; an inhibitor with its key.
fn reasons(reasons: &[RebootReason]) -> String {
    reasons
        .iter()
        .map(|r| match r {
            RebootReason::Kernel => "kernel".to_owned(),
            RebootReason::Initrd => "initrd".to_owned(),
            RebootReason::KernelModules => "kernel-modules".to_owned(),
            RebootReason::Systemd => "systemd".to_owned(),
            RebootReason::KernelParams => "kernel-params".to_owned(),
            RebootReason::SwitchInhibitor(key) => format!("switch-inhibitors ({key})"),
            RebootReason::InitInterface => "init-interface-version".to_owned(),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn action_name(action: Action) -> &'static str {
    match action {
        Action::Switch => "switch",
        Action::Boot => "boot",
        Action::Reboot => "reboot",
    }
}

fn class(class: Class) -> Span {
    let (text, style) = match class {
        Class::Unchanged => ("unchanged", DIM),
        Class::ConfigOnly => ("config only", PLAIN),
        Class::Restarts => ("restarts", PLAIN),
        Class::Reboot => ("reboot", YELLOW),
        Class::RebootPending => ("reboot pending", YELLOW),
        Class::Offline => ("offline", RED),
        Class::PrepareFailed => ("prepare failed", RED),
        Class::Unsupported => ("apply unsupported", DIM),
    };
    span(text, style)
}

const PLAIN: Style = Style::PLAIN;
const DIM: Style = Style::DIM;
const BOLD: Style = Style {
    bold: true,
    ..PLAIN
};
const RED: Style = Style {
    color: Some(Color::Red),
    ..PLAIN
};
const YELLOW: Style = Style {
    color: Some(Color::Yellow),
    ..PLAIN
};

fn span(text: impl AsRef<str>, style: Style) -> Span {
    Span {
        text: view::escape(text.as_ref()),
        style,
    }
}

fn plain(text: impl AsRef<str>) -> Span {
    span(text, PLAIN)
}

fn node(indent: usize, spans: Vec<Span>, children: Vec<Node>) -> Node {
    Node {
        indent,
        spans,
        kind: Kind::Text,
        children,
    }
}
