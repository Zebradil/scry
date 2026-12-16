//! The policy (spec 15.5): `scryRollout.<system>` of the fleet's flake, read through scry's hook
//! transform, validated against the source's configurations, and its hooks built. Readings: ADR
//! 0090.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};

use super::impact::BUILT_IN_CRITICAL;
use super::types::{Group, Hook, Hooks, Phase, Policy, Timeouts};
use crate::exec::{Command, Exec};
use crate::source::success;
use crate::transport::machine::Machine;

/// The `--apply` function: every hook string `s` becomes `{ exe, installables }`, the
/// installables from `builtins.getContext s` (spec 15.5). A hook that is not a string fails the
/// evaluation with its place named; any other value of the wrong type passes through, for the
/// shape check to name.
const TRANSFORM: &str = r#"p:
let
  inherit (builtins) attrValues concatLists getContext isAttrs isList isString mapAttrs typeOf;
  hook = at: s: if isString s then {
    exe = builtins.unsafeDiscardStringContext s;
    installables = concatLists (attrValues (mapAttrs (path: c:
      (if c.path or false then [ path ] else [ ])
      ++ (if c.allOutputs or false then [ "${path}^*" ] else [ ])
      ++ map (o: "${path}^${o}") (c.outputs or [ ])) (getContext s)));
  } else throw "policy ${at}: a hook must be a string, got ${typeOf s}";
  hooks = at: h: if isAttrs h
    then mapAttrs (phase: l: if isList l then map (hook "${at}hooks.${phase}") l else l) h
    else h;
  withHooks = at: x: if isAttrs x && x ? hooks then x // { hooks = hooks at x.hooks; } else x;
  each = at: g: if isAttrs g then mapAttrs (name: withHooks "${at}.${name}.") g else g;
in
if isAttrs p then
  withHooks "" p
  // (if p ? groups then { groups = each "groups" p.groups; } else { })
  // (if p ? hosts then { hosts = each "hosts" p.hosts; } else { })
else p"#;

/// Reads and validates `scryRollout.<system>` of `flake`, `<system>` being this machine's.
/// `names` are every configuration of the source, selected or not. A flake without the output
/// has the default policy.
pub async fn read(exec: &dyn Exec, flake: &str, names: &[String]) -> Result<Policy> {
    let system = system(exec).await?;
    let attribute = format!("scryRollout.{system}");
    let installable = format!("{flake}#{attribute}");
    let eval = Command::new(
        "nix",
        [
            "--extra-experimental-features",
            "nix-command flakes",
            "eval",
            "--json",
            "--no-write-lock-file",
            installable.as_str(),
            "--apply",
            TRANSFORM,
        ],
    );
    let output = exec.run(&Machine::Local, eval).await?;
    // Nix lists the prefixed attribute paths it tried, the requested one last.
    let missing = format!("'{attribute}'");
    if !output.success()
        && String::from_utf8_lossy(&output.stderr).lines().any(|line| {
            line.contains("does not provide attribute") && line.trim_end().ends_with(&missing)
        })
    {
        return Ok(Policy::default());
    }
    let stdout =
        success("nix", output).with_context(|| format!("evaluating the policy {installable}"))?;
    let policy = parse(&stdout).with_context(|| format!("reading the policy {installable}"))?;
    validate(&policy, names)?;
    Ok(policy)
}

/// The shape check, naming the offender's attribute path.
fn parse(json: &[u8]) -> Result<Policy> {
    let mut json = serde_json::Deserializer::from_slice(json);
    serde_path_to_error::deserialize(&mut json).map_err(|error| {
        let message = error.inner().to_string();
        // The position is in Nix's one-line output, which nobody sees.
        let message = message
            .rsplit_once(" at line ")
            .map_or(message.as_str(), |(message, _)| message);
        match error.path().to_string().as_str() {
            "." => anyhow!("policy: {message}"),
            path => anyhow!("policy {path}: {message}"),
        }
    })
}

/// This machine's Nix system, such as `x86_64-linux`. `builtins.currentSystem` needs
/// `--impure`, which holds for this call only.
async fn system(exec: &dyn Exec) -> Result<String> {
    let command = Command::new(
        "nix",
        [
            "--extra-experimental-features",
            "nix-command",
            "eval",
            "--impure",
            "--raw",
            "--expr",
            "builtins.currentSystem",
        ],
    );
    let output = exec.run(&Machine::Local, command).await?;
    let stdout = success("nix", output).context("reading this machine's Nix system")?;
    Ok(String::from_utf8_lossy(&stdout).trim().to_owned())
}

/// Builds every hook's installables in one `nix build`, linked from `<temp_dir>/hooks`, `hooks-1`
/// and so on, so a garbage collection during approval cannot remove them. A failure is fatal,
/// with the end of Nix's output. The output is captured, so the caller announces the wait
/// (spec 4.4).
///
/// The `.drv` files [`read`] evaluated have no root until this links their outputs: call it
/// right after [`read`], with nothing in between that waits long enough for a collection.
pub async fn build(exec: &dyn Exec, policy: &Policy, temp_dir: &Path) -> Result<()> {
    let installables: BTreeSet<&str> = hooks(policy)
        .flat_map(|hook| hook.installables.iter().map(String::as_str))
        .collect();
    if installables.is_empty() {
        return Ok(());
    }
    let out_link = temp_dir.join("hooks");
    let out_link = out_link.to_string_lossy();
    let args = [
        "--extra-experimental-features",
        "nix-command",
        "build",
        "--out-link",
        &*out_link,
    ];
    let command = Command::new("nix", args.into_iter().chain(installables));
    let output = exec.run(&Machine::Local, command).await?;
    if !output.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let lines: Vec<&str> = stderr.lines().collect();
        let tail = lines[lines.len().saturating_sub(20)..].join("\n");
        let exit = output
            .code
            .map_or_else(|| "killed by a signal".to_owned(), |c| format!("exit {c}"));
        bail!("building the policy's hooks failed ({exit}):\n{tail}");
    }
    Ok(())
}

/// Every hook of every level and phase.
fn hooks(policy: &Policy) -> impl Iterator<Item = &Hook> {
    std::iter::once(&policy.hooks)
        .chain(policy.groups.values().map(|g| &g.hooks))
        .chain(policy.hosts.values().map(|h| &h.hooks))
        .flat_map(|h| {
            h.check
                .iter()
                .chain(&h.pre)
                .chain(&h.pre_reboot)
                .chain(&h.post)
        })
}

/// The checks of spec 15.5, each failing with the offender named.
fn validate(policy: &Policy, names: &[String]) -> Result<()> {
    let configurations: BTreeSet<&str> = names.iter().map(String::as_str).collect();
    if !policy.hooks.check.is_empty() {
        bail!("policy hooks.check: check hooks run per host, not at the run level");
    }
    if !policy.hooks.pre_reboot.is_empty() {
        bail!("policy hooks.preReboot: preReboot hooks run per host, not at the run level");
    }
    timeouts("timeouts", &policy.timeouts)?;

    let mut group_of: BTreeMap<&str, &str> = BTreeMap::new();
    for (group, g) in &policy.groups {
        if configurations.contains(group.as_str()) {
            bail!("policy groups.{group}: {group} is both a group and a configuration");
        }
        if g.concurrency < 1 {
            bail!("policy groups.{group}.concurrency: 0 is below 1");
        }
        timeouts(&format!("groups.{group}.timeouts"), &g.timeouts)?;
        for member in &g.members {
            if !configurations.contains(member.as_str()) {
                bail!("policy groups.{group}.members: {member} is no configuration");
            }
            match group_of.insert(member, group) {
                Some(other) if other == group => {
                    bail!("policy groups.{group}.members: {member} is listed twice")
                }
                Some(other) => bail!("policy groups: {member} is in both {other} and {group}"),
                None => {}
            }
        }
    }
    for (host, h) in &policy.hosts {
        if !configurations.contains(host.as_str()) {
            bail!("policy hosts.{host}: {host} is no configuration");
        }
        timeouts(&format!("hosts.{host}.timeouts"), &h.timeouts)?;
    }

    // Edges point from the host that ends first to the one that starts after it.
    let mut edges: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for g in policy.groups.values() {
        for pair in g.members.windows(2) {
            edges.entry(&pair[0]).or_default().insert(&pair[1]);
        }
    }
    for (key, earlier) in &policy.after {
        let later = start_nodes(policy, &configurations, "after", key)?;
        let at = format!("after.{key}");
        for name in earlier {
            for first in start_nodes(policy, &configurations, &at, name)? {
                edges.entry(first).or_default().extend(&later);
            }
        }
    }
    if let Some(cycle) = cycle(&edges) {
        bail!("policy: the start graph has a cycle: {}", cycle.join(" → "));
    }
    Ok(())
}

/// The configurations an `after` name stands for: a group's members, or the configuration.
fn start_nodes<'p>(
    policy: &'p Policy,
    configurations: &BTreeSet<&str>,
    at: &str,
    name: &'p str,
) -> Result<Vec<&'p str>> {
    match policy.groups.get(name) {
        Some(g) => Ok(g.members.iter().map(String::as_str).collect()),
        None if configurations.contains(name) => Ok(vec![name]),
        None => bail!("policy {at}: {name} is neither a configuration nor a group"),
    }
}

fn timeouts(at: &str, t: &Timeouts) -> Result<()> {
    let fields = [
        ("activation", t.activation),
        ("rebootDown", t.reboot_down),
        ("rebootUp", t.reboot_up),
        ("settle", t.settle),
        ("hook", t.hook),
    ];
    match fields.iter().find(|(_, value)| *value == Some(0)) {
        Some((field, _)) => bail!("policy {at}.{field}: 0 s is below 1 s"),
        None => Ok(()),
    }
}

/// A cycle of `edges`, as the hosts along it with the first repeated at the end.
fn cycle<'a>(edges: &BTreeMap<&'a str, BTreeSet<&'a str>>) -> Option<Vec<&'a str>> {
    fn visit<'a>(
        node: &'a str,
        edges: &BTreeMap<&'a str, BTreeSet<&'a str>>,
        path: &mut Vec<&'a str>,
        done: &mut BTreeSet<&'a str>,
    ) -> Option<Vec<&'a str>> {
        if let Some(start) = path.iter().position(|&n| n == node) {
            let mut cycle = path[start..].to_vec();
            cycle.push(node);
            return Some(cycle);
        }
        if done.contains(node) {
            return None;
        }
        path.push(node);
        for &next in edges.get(node).into_iter().flatten() {
            if let Some(cycle) = visit(next, edges, path, done) {
                return Some(cycle);
            }
        }
        path.pop();
        done.insert(node);
        None
    }
    let mut done = BTreeSet::new();
    edges
        .keys()
        .find_map(|&node| visit(node, edges, &mut Vec::new(), &mut done))
}

/// The group `host` is a member of.
pub fn group_of<'a>(policy: &'a Policy, host: &str) -> Option<&'a Group> {
    policy
        .groups
        .values()
        .find(|group| group.members.iter().any(|m| m == host))
}

/// `host`'s timeouts, merged field by field host over group over run level over
/// [`Timeouts::DEFAULT`], so every field is set (spec 15.5).
pub fn host_timeouts(policy: &Policy, host: &str) -> Timeouts {
    let levels = [
        policy.hosts.get(host).map(|h| h.timeouts),
        group_of(policy, host).map(|g| g.timeouts),
        Some(policy.timeouts),
        Some(Timeouts::DEFAULT),
    ];
    let pick = |field: fn(&Timeouts) -> Option<u64>| levels.iter().flatten().find_map(field);
    Timeouts {
        activation: pick(|t| t.activation),
        reboot_down: pick(|t| t.reboot_down),
        reboot_up: pick(|t| t.reboot_up),
        settle: pick(|t| t.settle),
        hook: pick(|t| t.hook),
    }
}

/// `host`'s own hooks of `phase` in run order: group then host, and for `post` host then group
/// (spec 15.5). The run level's hooks run once for the whole run, so they are not included.
pub fn host_hooks<'a>(policy: &'a Policy, host: &str, phase: Phase) -> Vec<&'a Hook> {
    let of = |hooks: &'a Hooks| match phase {
        Phase::Check => &hooks.check,
        Phase::Pre => &hooks.pre,
        Phase::PreReboot => &hooks.pre_reboot,
        Phase::Post => &hooks.post,
    };
    let group = group_of(policy, host).map(|g| of(&g.hooks));
    let own = policy.hosts.get(host).map(|h| of(&h.hooks));
    let (first, second) = match phase {
        Phase::Post => (own, group),
        Phase::Check | Phase::Pre | Phase::PreReboot => (group, own),
    };
    first.into_iter().chain(second).flatten().collect()
}

/// The built-in critical units plus the policy's `criticalUnits` for the run, `host`'s group
/// and `host` (spec 15.4, 15.5).
pub fn host_critical_units(policy: &Policy, host: &str) -> Vec<String> {
    let group = group_of(policy, host).map(|g| &g.critical_units);
    let own = policy.hosts.get(host).map(|h| &h.critical_units);
    BUILT_IN_CRITICAL
        .iter()
        .map(|&u| u.to_owned())
        .chain(policy.critical_units.iter().cloned())
        .chain(group.into_iter().flatten().cloned())
        .chain(own.into_iter().flatten().cloned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::Output;
    use crate::exec::fake::{Fake, exit, ok};

    const NAMES: [&str; 5] = ["node-a", "node-b", "node-c", "web-a", "web-b"];

    fn names() -> Vec<String> {
        NAMES.map(String::from).to_vec()
    }

    /// This machine's system is `x86_64-linux`, and the policy's evaluation of `/fleet` answers
    /// `eval`.
    fn fake(eval: Output) -> Fake {
        Fake::new()
            .on(
                Machine::Local,
                "nix",
                &[
                    "--extra-experimental-features",
                    "nix-command",
                    "eval",
                    "--impure",
                    "--raw",
                    "--expr",
                    "builtins.currentSystem",
                ],
                ok("x86_64-linux"),
            )
            .rule(move |m, c| {
                let installable = c.args.get(5).map(String::as_str);
                (*m == Machine::Local
                    && c.args[2] == "eval"
                    && installable == Some("/fleet#scryRollout.x86_64-linux")
                    && c.args.last().map(String::as_str) == Some(TRANSFORM))
                .then(|| eval.clone())
            })
    }

    async fn read_with(eval: Output) -> Result<Policy> {
        read(&fake(eval), "/fleet", &names()).await
    }

    #[tokio::test]
    async fn a_missing_output_is_the_default_policy() {
        let missing = "error: flake 'path:/fleet' does not provide attribute \
            'packages.x86_64-linux.scryRollout.x86_64-linux', \
            'legacyPackages.x86_64-linux.scryRollout.x86_64-linux' or 'scryRollout.x86_64-linux'\n";
        assert_eq!(
            read_with(exit(1, missing)).await.unwrap(),
            Policy::default()
        );
        // Only the requested attribute counts.
        let thrown = "error:\n  … while calling the 'throw' builtin\n  error: does not provide attribute 'lock'\n";
        let error = read_with(exit(1, thrown)).await.unwrap_err();
        assert!(format!("{error:#}").ends_with("error: does not provide attribute 'lock'"));
    }

    #[tokio::test]
    async fn other_failures_are_fatal() {
        let error = read_with(exit(
            1,
            "error:\n  … while evaluating\n  error: undefined variable 'lock'\n",
        ))
        .await
        .unwrap_err();
        assert_eq!(
            format!("{error:#}"),
            "evaluating the policy /fleet#scryRollout.x86_64-linux: `nix` failed (exit 1): \
             error: undefined variable 'lock'"
        );
        let error = read_with(ok(r#"{ "hooks": { "pre": [ { "exe": "/x" } ] } }"#))
            .await
            .unwrap_err();
        assert_eq!(
            error.root_cause().to_string(),
            "policy hooks.pre[0]: missing field `installables`"
        );
        let shapes = [
            (r#"{ "group": {} }"#, "policy group: unknown field `group`"),
            (
                r#"{ "groups": { "g": { "concurrency": -1 } } }"#,
                "policy groups.g.concurrency: invalid value: integer `-1`, expected usize",
            ),
            (
                r#"{ "hosts": { "web-a": { "timeouts": { "hook": 1.5 } } } }"#,
                "policy hosts.web-a.timeouts.hook: invalid type: floating point `1.5`, expected u64",
            ),
        ];
        for (json, message) in shapes {
            let error = read_with(ok(json)).await.unwrap_err();
            let cause = error.root_cause().to_string();
            assert!(cause.starts_with(message), "{cause}");
        }
    }

    #[tokio::test]
    async fn a_valid_policy_reads() {
        let policy = read_with(ok(r#"{
              "hooks": { "pre": [ { "exe": "/nix/store/x-lock/bin/lock", "installables": [ "/nix/store/x-lock.drv^out" ] } ] },
              "groups": { "nodes": { "members": [ "node-a", "node-b" ] } },
              "after": { "web-a": [ "nodes" ] }
            }"#))
        .await
        .unwrap();
        assert_eq!(policy.groups["nodes"].concurrency, 1);
        assert_eq!(policy.after["web-a"], ["nodes"]);
    }

    fn check(json: &str) -> Result<(), String> {
        let policy: Policy = serde_json::from_str(json).unwrap();
        validate(&policy, &names()).map_err(|e| e.to_string())
    }

    #[test]
    fn valid_policies_pass() {
        check("{}").unwrap();
        check(
            r#"{
              "groups": {
                "nodes": { "members": [ "node-a", "node-b", "node-c" ], "concurrency": 2 },
                "web": { "members": [ "web-a" ], "timeouts": { "hook": 1 } }
              },
              "hosts": { "web-b": { "hooks": { "check": [ { "exe": "/x", "installables": [] } ] } } },
              "after": { "web": [ "nodes" ], "web-b": [ "web", "node-c" ], "node-b": [ "node-a" ] }
            }"#,
        )
        .unwrap();
    }

    #[test]
    fn every_validation_error_names_its_offender() {
        let cases = [
            (
                r#"{ "groups": { "nodes": { "members": [ "node-a", "node-x" ] } } }"#,
                "policy groups.nodes.members: node-x is no configuration",
            ),
            (
                r#"{ "hosts": { "web-x": {} } }"#,
                "policy hosts.web-x: web-x is no configuration",
            ),
            (
                r#"{ "groups": { "nodes": { "members": [ "node-a", "node-b", "node-a" ] } } }"#,
                "policy groups.nodes.members: node-a is listed twice",
            ),
            (
                r#"{ "groups": { "a": { "members": [ "node-a" ] }, "b": { "members": [ "node-b", "node-a" ] } } }"#,
                "policy groups: node-a is in both a and b",
            ),
            (
                r#"{ "groups": { "web-a": { "members": [ "web-b" ] } } }"#,
                "policy groups.web-a: web-a is both a group and a configuration",
            ),
            (
                r#"{ "after": { "web-x": [ "web-a" ] } }"#,
                "policy after: web-x is neither a configuration nor a group",
            ),
            (
                r#"{ "after": { "web-a": [ "nodes" ] } }"#,
                "policy after.web-a: nodes is neither a configuration nor a group",
            ),
            (
                r#"{ "after": { "web-a": [ "web-b" ], "web-b": [ "web-a" ] } }"#,
                "policy: the start graph has a cycle: web-a → web-b → web-a",
            ),
            (
                r#"{ "after": { "web-a": [ "web-a" ] } }"#,
                "policy: the start graph has a cycle: web-a → web-a",
            ),
            // A member after its own group waits for itself.
            (
                r#"{ "groups": { "nodes": { "members": [ "node-a", "node-b" ] } }, "after": { "node-b": [ "nodes" ] } }"#,
                "policy: the start graph has a cycle: node-b → node-b",
            ),
            // Member order holds whatever the concurrency.
            (
                r#"{ "groups": { "nodes": { "members": [ "node-a", "node-b", "node-c" ], "concurrency": 3 } }, "after": { "node-a": [ "node-c" ] } }"#,
                "policy: the start graph has a cycle: node-a → node-b → node-c → node-a",
            ),
            // Through a group on both sides of an edge.
            (
                r#"{ "groups": { "nodes": { "members": [ "node-a" ] }, "web": { "members": [ "web-a" ] } }, "after": { "nodes": [ "web" ], "web-a": [ "node-a" ] } }"#,
                "policy: the start graph has a cycle: node-a → web-a → node-a",
            ),
            (
                r#"{ "groups": { "nodes": { "members": [ "node-a" ], "concurrency": 0 } } }"#,
                "policy groups.nodes.concurrency: 0 is below 1",
            ),
            (
                r#"{ "hooks": { "check": [ { "exe": "/x", "installables": [] } ] } }"#,
                "policy hooks.check: check hooks run per host, not at the run level",
            ),
            (
                r#"{ "hooks": { "preReboot": [ { "exe": "/x", "installables": [] } ] } }"#,
                "policy hooks.preReboot: preReboot hooks run per host, not at the run level",
            ),
            (
                r#"{ "timeouts": { "settle": 0 } }"#,
                "policy timeouts.settle: 0 s is below 1 s",
            ),
            (
                r#"{ "groups": { "nodes": { "timeouts": { "rebootUp": 0 } } } }"#,
                "policy groups.nodes.timeouts.rebootUp: 0 s is below 1 s",
            ),
            (
                r#"{ "hosts": { "web-a": { "timeouts": { "activation": 0 } } } }"#,
                "policy hosts.web-a.timeouts.activation: 0 s is below 1 s",
            ),
        ];
        for (json, message) in cases {
            assert_eq!(check(json), Err(message.to_owned()), "{json}");
        }
    }

    fn hook(installables: &[&str]) -> Hook {
        Hook {
            exe: "/nix/store/x-hook/bin/hook".into(),
            installables: installables.iter().map(|&i| i.to_owned()).collect(),
        }
    }

    #[tokio::test]
    async fn hooks_build_once_each_linked_from_the_temporary_directory() {
        let mut policy = Policy::default();
        policy.hooks.pre = vec![hook(&["/nix/store/a.drv^out"]), hook(&[])];
        policy.groups.insert("nodes".into(), Default::default());
        let nodes = policy.groups.get_mut("nodes").unwrap();
        nodes.hooks.check = vec![hook(&["/nix/store/b.drv^dev", "/nix/store/a.drv^out"])];
        policy.hosts.insert("web-a".into(), Default::default());
        policy.hosts.get_mut("web-a").unwrap().hooks.post = vec![hook(&["/nix/store/c.drv^*"])];
        policy.hosts.get_mut("web-a").unwrap().hooks.pre_reboot =
            vec![hook(&["/nix/store/d.drv^out"])];
        let fake = Fake::new().on(
            Machine::Local,
            "nix",
            &[
                "--extra-experimental-features",
                "nix-command",
                "build",
                "--out-link",
                "/tmp/run/hooks",
                "/nix/store/a.drv^out",
                "/nix/store/b.drv^dev",
                "/nix/store/c.drv^*",
                "/nix/store/d.drv^out",
            ],
            ok(""),
        );
        build(&fake, &policy, Path::new("/tmp/run")).await.unwrap();

        // Nothing to build runs nothing: the fake has no rule.
        policy = Policy::default();
        policy.hooks.pre = vec![hook(&[])];
        build(&Fake::new(), &policy, Path::new("/tmp/run"))
            .await
            .unwrap();

        policy.hooks.pre = vec![hook(&["/nix/store/a.drv^out"])];
        // Nix 2.35's wording: the reason and the log follow the `error:` line.
        let stderr = "this derivation will be built:\n  /nix/store/a.drv\n\
            building '/nix/store/a.drv'...\n\
            error: Cannot build '/nix/store/a.drv'.\n       Reason: builder failed with exit code 1.\n\
            \x20      Output paths:\n         /nix/store/a\n       Last 1 log lines:\n\
            \x20      > cannot reach the cluster\n       For full logs, run:\n\
            \x20        nix log /nix/store/a.drv\n";
        let failing = Fake::new().rule(move |_, c| (c.args[2] == "build").then(|| exit(1, stderr)));
        let error = build(&failing, &policy, Path::new("/tmp/run"))
            .await
            .unwrap_err();
        let message = error.to_string();
        let (head, tail) = message.split_once('\n').unwrap();
        assert_eq!(head, "building the policy's hooks failed (exit 1):");
        assert_eq!(tail, stderr.trim_end());
    }

    /// The transform and the hook build under real Nix, on flakes without inputs in a temporary
    /// directory: offline, but skipped where Nix cannot run (the package build's sandbox has no
    /// `nix`).
    #[tokio::test]
    async fn hooks_split_and_build_under_real_nix() {
        let Ok(exec) = crate::exec::process::Process::from_env() else {
            eprintln!("skipped: no usable seam");
            return;
        };
        let system = match system(&exec).await {
            Ok(system) => system,
            Err(error) => {
                eprintln!("skipped: {error:#}");
                return;
            }
        };
        let dir = tempfile::tempdir().unwrap();
        let fleet = dir.path().join("fleet");
        std::fs::create_dir(&fleet).unwrap();
        std::fs::write(fleet.join("x.sh"), "echo 3 builds running\n").unwrap();
        let reference = fleet.to_string_lossy();
        let names = ["node-a".to_owned(), "web-a".to_owned()];
        let read_flake = |outputs: String| {
            std::fs::write(
                fleet.join("flake.nix"),
                format!("{{ outputs = _: {outputs}; }}"),
            )
            .unwrap();
            read(&exec, &reference, &names)
        };

        let policy = read_flake(format!(
            r#"let
              multi = derivation {{
                name = "multi";
                system = "{system}";
                builder = "/bin/sh";
                args = [ "-c" "echo > $out; echo > $dev" ];
                outputs = [ "out" "dev" ];
              }};
            in {{
              scryRollout.{system} = {{
                criticalUnits = [ "buildkit.service" ];
                hooks.post = [ multi.drvPath ];
                groups.nodes = {{ members = [ "node-a" ]; hooks.pre = [ "${{multi.dev}}/bin/drain" ]; }};
                hosts.web-a.hooks.check = [ "${{./x.sh}}" ];
              }};
            }}"#
        ))
        .await
        .unwrap();
        assert_eq!(policy.critical_units, ["buildkit.service"]);
        let script = &policy.hosts["web-a"].hooks.check[0];
        assert!(script.exe.ends_with("-x.sh"), "{script:?}");
        assert_eq!(script.installables, std::slice::from_ref(&script.exe));
        let drain = &policy.groups["nodes"].hooks.pre[0];
        let dev = drain.exe.strip_suffix("/bin/drain").unwrap();
        assert!(dev.ends_with("-multi-dev"), "{drain:?}");
        let [dev_installable] = &drain.installables[..] else {
            panic!("{drain:?}")
        };
        let drv = dev_installable.strip_suffix("^dev").unwrap();
        assert!(drv.ends_with("-multi.drv"), "{drain:?}");
        let all = &policy.hooks.post[0];
        assert_eq!(all.exe, drv);
        assert_eq!(all.installables, [format!("{drv}^*")]);

        let run = dir.path().join("run");
        std::fs::create_dir(&run).unwrap();
        build(&exec, &policy, &run).await.unwrap();
        let mut built: Vec<String> = std::fs::read_dir(&run)
            .unwrap()
            .map(|entry| {
                let link = entry.unwrap().path();
                assert!(
                    link.file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("hooks")
                );
                let target = std::fs::read_link(&link).unwrap();
                assert!(target.exists(), "{}", target.display());
                target.to_string_lossy().into_owned()
            })
            .collect();
        // `^dev` and `^*` both link the dev output.
        built.sort();
        built.dedup();
        assert_eq!(built.len(), 3, "{built:?}");
        assert!(built.contains(&script.exe), "{built:?}");
        assert!(built.iter().any(|p| p == dev), "{built:?}");
        assert!(built.iter().any(|p| p.ends_with("-multi")), "{built:?}");

        let error = read_flake(format!(
            r#"{{ scryRollout.{system}.hosts.web-a.hooks.check = [ {{ exe = "/x"; installables = [ ]; }} ]; }}"#
        ))
        .await
        .unwrap_err();
        assert!(
            format!("{error:#}").ends_with(
                "error: policy hosts.web-a.hooks.check: a hook must be a string, got set"
            ),
            "{error:#}"
        );

        let other = if system == "x86_64-linux" {
            "aarch64-linux"
        } else {
            "x86_64-linux"
        };
        let elsewhere = read_flake(format!("{{ scryRollout.{other}.hooks.pre = [ \"/x\" ]; }}"));
        assert_eq!(elsewhere.await.unwrap(), Policy::default());
        assert_eq!(read_flake("{ }".into()).await.unwrap(), Policy::default());
    }

    #[test]
    fn per_host_merges() {
        let hook = |exe: &str| format!(r#"{{ "exe": "/hooks/bin/{exe}", "installables": [] }}"#);
        let policy: Policy = serde_json::from_str(&format!(
            r#"{{
              "criticalUnits": [ "run.service" ],
              "timeouts": {{ "hook": 60, "settle": 30 }},
              "hooks": {{ "pre": [ {run} ] }},
              "groups": {{ "nodes": {{
                "members": [ "node-a" ],
                "criticalUnits": [ "k3s.service" ],
                "timeouts": {{ "hook": 50, "activation": 40 }},
                "hooks": {{ "pre": [ {group} ], "preReboot": [ {group} ], "post": [ {group} ] }}
              }} }},
              "hosts": {{ "node-a": {{
                "criticalUnits": [ "etcd.service" ],
                "timeouts": {{ "hook": 20 }},
                "hooks": {{ "pre": [ {host} ], "preReboot": [ {host} ], "post": [ {host} ] }}
              }} }}
            }}"#,
            run = hook("lock"),
            group = hook("drain"),
            host = hook("cordon"),
        ))
        .unwrap();

        let node = host_critical_units(&policy, "node-a");
        assert_eq!(node[..6], BUILT_IN_CRITICAL.map(str::to_owned));
        assert_eq!(node[6..], ["run.service", "k3s.service", "etcd.service"]);
        assert_eq!(host_critical_units(&policy, "web-a")[6..], ["run.service"]);

        let timeouts = |host| host_timeouts(&policy, host);
        let node = Timeouts {
            activation: Some(40),
            reboot_down: Some(120),
            reboot_up: Some(600),
            settle: Some(30),
            hook: Some(20),
        };
        assert_eq!(timeouts("node-a"), node);
        assert_eq!(timeouts("web-a").hook, Some(60));
        assert_eq!(timeouts("web-a").activation, Some(600));
        assert_eq!(
            host_timeouts(&Policy::default(), "web-a"),
            Timeouts::DEFAULT
        );

        let names = |phase| -> Vec<&str> {
            host_hooks(&policy, "node-a", phase)
                .iter()
                .map(|h| h.exe.as_str())
                .collect()
        };
        assert_eq!(names(Phase::Pre), ["/hooks/bin/drain", "/hooks/bin/cordon"]);
        assert_eq!(
            names(Phase::PreReboot),
            ["/hooks/bin/drain", "/hooks/bin/cordon"]
        );
        assert_eq!(
            names(Phase::Post),
            ["/hooks/bin/cordon", "/hooks/bin/drain"]
        );
        assert!(names(Phase::Check).is_empty());
        assert!(host_hooks(&policy, "web-a", Phase::Pre).is_empty());
        assert_eq!(group_of(&policy, "node-a").unwrap().members, ["node-a"]);
    }
}
