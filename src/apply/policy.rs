//! The policy (spec 15.5): `scryRollout.<system>` of the fleet's flake, read through scry's hook
//! transform, validated against the source's configurations, and its hooks built. Readings: ADR
//! 0090.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::types::{Hook, Policy, Timeouts};
use crate::exec::{Command, Exec};
use crate::source::success;
use crate::transport::machine::Machine;

/// The `--apply` function: every hook string `s` becomes `{ exe, installables }`, the
/// installables from `builtins.getContext s` (spec 15.5). A value of the wrong type passes
/// through untouched, so deserializing reports it in scry's words rather than as a Nix type
/// error.
const TRANSFORM: &str = r#"p:
let
  inherit (builtins) attrValues concatLists getContext isAttrs isList isString mapAttrs;
  hook = s: if isString s then {
    exe = builtins.unsafeDiscardStringContext s;
    installables = concatLists (attrValues (mapAttrs (drv: c:
      (if c.allOutputs or false then [ "${drv}^*" ] else [ ])
      ++ map (o: "${drv}^${o}") (c.outputs or [ ])) (getContext s)));
  } else s;
  hooks = h: if isAttrs h then mapAttrs (_: l: if isList l then map hook l else l) h else h;
  withHooks = x: if isAttrs x && x ? hooks then x // { hooks = hooks x.hooks; } else x;
  each = g: if isAttrs g then mapAttrs (_: withHooks) g else g;
in
if isAttrs p then
  withHooks p
  // (if p ? groups then { groups = each p.groups; } else { })
  // (if p ? hosts then { hosts = each p.hosts; } else { })
else p"#;

/// Reads and validates `scryRollout.<system>` of `flake`, `<system>` being this machine's.
/// `names` are every configuration of the source, selected or not. A flake without the output
/// has the default policy.
pub async fn read(exec: &dyn Exec, flake: &str, names: &[String]) -> Result<Policy> {
    let system = system(exec).await?;
    let installable = format!("{flake}#scryRollout.{system}");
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
    if !output.success()
        && String::from_utf8_lossy(&output.stderr).contains("does not provide attribute")
    {
        return Ok(Policy::default());
    }
    let stdout =
        success("nix", output).with_context(|| format!("evaluating the policy {installable}"))?;
    let policy: Policy = serde_json::from_slice(&stdout)
        .with_context(|| format!("reading the policy {installable}"))?;
    validate(&policy, names)?;
    Ok(policy)
}

/// This machine's Nix system, such as `x86_64-linux`.
async fn system(exec: &dyn Exec) -> Result<String> {
    let command = Command::new(
        "nix",
        [
            "--extra-experimental-features",
            "nix-command",
            "config",
            "show",
            "system",
        ],
    );
    let output = exec.run(&Machine::Local, command).await?;
    let stdout = success("nix", output).context("reading this machine's Nix system")?;
    Ok(String::from_utf8_lossy(&stdout).trim().to_owned())
}

/// Builds every hook's installables in one `nix build`, linked from `<temp_dir>/hooks`, `hooks-1`
/// and so on, so a garbage collection during approval cannot remove them. A failure is fatal.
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
    success("nix", output).context("building the policy's hooks")?;
    Ok(())
}

/// Every hook of every level and phase.
fn hooks(policy: &Policy) -> impl Iterator<Item = &Hook> {
    std::iter::once(&policy.hooks)
        .chain(policy.groups.values().map(|g| &g.hooks))
        .chain(policy.hosts.values().map(|h| &h.hooks))
        .flat_map(|h| h.check.iter().chain(&h.pre).chain(&h.post))
}

/// The checks of spec 15.5, each failing with the offender named.
fn validate(policy: &Policy, names: &[String]) -> Result<()> {
    let configurations: BTreeSet<&str> = names.iter().map(String::as_str).collect();
    if !policy.hooks.check.is_empty() {
        bail!("policy hooks.check: check hooks run per host, not at the run level");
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::Output;
    use crate::exec::fake::{Fake, exit, ok};

    const NAMES: [&str; 5] = ["node-a", "node-b", "node-c", "web-a", "web-b"];

    fn names() -> Vec<String> {
        NAMES.map(String::from).to_vec()
    }

    /// `nix config show system` says `x86_64-linux`, and the policy's evaluation of `/fleet`
    /// answers `eval`.
    fn fake(eval: Output) -> Fake {
        Fake::new()
            .on(
                Machine::Local,
                "nix",
                &[
                    "--extra-experimental-features",
                    "nix-command",
                    "config",
                    "show",
                    "system",
                ],
                ok("x86_64-linux\n"),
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
        assert!(format!("{error:#}").contains("missing field `installables`"));
        let error = read_with(ok(r#"{ "group": {} }"#)).await.unwrap_err();
        assert!(format!("{error:#}").contains("unknown field `group`"));
        let error = read_with(ok(r#"{ "groups": { "g": { "concurrency": -1 } } }"#))
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("invalid value: integer `-1`"));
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
        let failing = Fake::new().rule(|_, c| {
            (c.args[2] == "build").then(|| {
                exit(
                    1,
                    "error: builder for '/nix/store/a.drv' failed with exit code 1\n",
                )
            })
        });
        let error = build(&failing, &policy, Path::new("/tmp/run"))
            .await
            .unwrap_err();
        assert_eq!(
            format!("{error:#}"),
            "building the policy's hooks: `nix` failed (exit 1): \
             error: builder for '/nix/store/a.drv' failed with exit code 1"
        );
    }

    /// The transform under real `nix eval`, on a flake without inputs in a temporary directory:
    /// offline, but skipped where `nix` is missing (the package build's sandbox).
    #[tokio::test]
    async fn the_transform_splits_hook_strings_under_real_nix() {
        if std::process::Command::new("nix")
            .arg("--version")
            .output()
            .is_err()
        {
            eprintln!("skipped: no nix on PATH");
            return;
        }
        let exec = crate::exec::process::Process::from_env().unwrap();
        let system = system(&exec).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let fleet = dir.path().join("fleet");
        std::fs::create_dir(&fleet).unwrap();
        std::fs::write(fleet.join("x.sh"), "echo 3 builds running\n").unwrap();
        let flake = format!(
            r#"{{
              outputs = _: let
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
              }};
            }}"#
        );
        std::fs::write(fleet.join("flake.nix"), flake).unwrap();
        let reference = fleet.to_string_lossy();
        let names = ["node-a".to_owned(), "web-a".to_owned()];
        let policy = read(&exec, &reference, &names).await.unwrap();

        assert_eq!(policy.critical_units, ["buildkit.service"]);
        let script = &policy.hosts["web-a"].hooks.check[0];
        assert!(script.exe.ends_with("-x.sh"), "{script:?}");
        assert!(script.installables.is_empty(), "{script:?}");
        let drain = &policy.groups["nodes"].hooks.pre[0];
        assert!(drain.exe.ends_with("-multi-dev/bin/drain"), "{drain:?}");
        let [dev] = &drain.installables[..] else {
            panic!("{drain:?}")
        };
        let drv = dev.strip_suffix("^dev").unwrap();
        assert!(drv.ends_with("-multi.drv"), "{drain:?}");
        let all = &policy.hooks.post[0];
        assert_eq!(all.exe, drv);
        assert_eq!(all.installables, [format!("{drv}^*")]);

        std::fs::write(fleet.join("flake.nix"), "{ outputs = _: { }; }").unwrap();
        assert_eq!(
            read(&exec, &reference, &names).await.unwrap(),
            Policy::default()
        );
    }
}
