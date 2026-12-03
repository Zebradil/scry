//! The scheduler (spec 15.8, 15.9) and the order preview (15.7). Pure: the executor asks
//! [`Schedule::start`] for the hosts to start now and reports each end to [`Schedule::end`],
//! which names the hosts a failure blocks. Readings of the spec: ADR 0110.
//!
//! The policy must be valid (`apply::policy`): a cycle in the start graph leaves its hosts
//! waiting forever.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroUsize;

use super::types::{Lane, Outcome, Policy, Preview, Stage};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Pending,
    Running,
    Ended,
    Blocked,
}

#[derive(Debug)]
struct Host {
    name: String,
    group: Option<usize>,
    /// Chosen hosts that must end before this one starts: its `after` edges, followed through
    /// hosts that are not chosen.
    after: Vec<usize>,
    /// Hosts that wait for this one: by `after`, or as the next chosen member of its group.
    next: Vec<usize>,
    /// Topological level in the start graph: `after` edges count 1, member order 0.
    level: usize,
    state: State,
}

#[derive(Debug)]
struct GroupRun {
    name: String,
    /// Chosen members in `members` order.
    members: Vec<usize>,
    concurrency: usize,
    /// Index into `members` of the next member to start.
    head: usize,
    running: usize,
}

/// The chosen hosts of one run and how far each has got.
#[derive(Debug)]
pub struct Schedule {
    /// Sorted by name.
    hosts: Vec<Host>,
    groups: Vec<GroupRun>,
    jobs: usize,
    ungrouped_running: usize,
    /// Start priority: by level, then name; a group member always after the one before it.
    order: Vec<usize>,
}

impl Schedule {
    /// `chosen` are the checked hosts; any other configuration the policy names holds nothing
    /// back. `jobs` bounds the hosts in no group that run at once.
    pub fn new<'a>(
        policy: &Policy,
        chosen: impl IntoIterator<Item = &'a str>,
        jobs: NonZeroUsize,
    ) -> Self {
        fn members<'p>(policy: &'p Policy, name: &'p str) -> Vec<&'p str> {
            match policy.groups.get(name) {
                Some(g) => g.members.iter().map(String::as_str).collect(),
                None => vec![name],
            }
        }

        let names: BTreeSet<&str> = chosen.into_iter().collect();
        let index: BTreeMap<&str, usize> = names.iter().enumerate().map(|(i, n)| (*n, i)).collect();

        let mut waits: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (left, rights) in &policy.after {
            for x in members(policy, left) {
                for right in rights {
                    waits.entry(x).or_default().extend(members(policy, right));
                }
            }
        }

        let mut groups = Vec::new();
        let mut group_of = vec![None; names.len()];
        for (name, group) in &policy.groups {
            let chosen: Vec<usize> = group
                .members
                .iter()
                .filter_map(|m| index.get(m.as_str()).copied())
                .collect();
            if chosen.is_empty() {
                continue;
            }
            for &m in &chosen {
                group_of[m] = Some(groups.len());
            }
            groups.push(GroupRun {
                name: name.clone(),
                members: chosen,
                concurrency: group.concurrency.max(1),
                head: 0,
                running: 0,
            });
        }

        let mut hosts: Vec<Host> = names
            .iter()
            .enumerate()
            .map(|(i, &name)| {
                let mut after = BTreeSet::new();
                let mut seen = BTreeSet::new();
                let mut stack: Vec<&str> = waits.get(name).cloned().unwrap_or_default();
                while let Some(y) = stack.pop() {
                    if !seen.insert(y) {
                        continue;
                    }
                    match index.get(y) {
                        Some(&j) => {
                            after.insert(j);
                        }
                        None => stack.extend(waits.get(y).into_iter().flatten().copied()),
                    }
                }
                Host {
                    name: name.to_owned(),
                    group: group_of[i],
                    after: after.into_iter().collect(),
                    next: Vec::new(),
                    level: 0,
                    state: State::Pending,
                }
            })
            .collect();

        // Out-edges of the start graph as (to, weight): `to` waits for the host.
        let mut out = vec![Vec::new(); hosts.len()];
        for (i, host) in hosts.iter().enumerate() {
            for &p in &host.after {
                out[p].push((i, 1));
            }
        }
        for group in &groups {
            for w in group.members.windows(2) {
                out[w[0]].push((w[1], 0));
            }
        }
        let mut indegree = vec![0; hosts.len()];
        for (i, edges) in out.iter().enumerate() {
            hosts[i].next = edges.iter().map(|&(j, _)| j).collect();
            for &(j, _) in edges {
                indegree[j] += 1;
            }
        }
        // A host is ready once its predecessors are popped, so its level is final; edge weights
        // are never negative, so levels pop in rising order, names breaking ties.
        let mut ready: BTreeSet<(usize, usize)> = (0..hosts.len())
            .filter(|&i| indegree[i] == 0)
            .map(|i| (0, i))
            .collect();
        let mut order = Vec::with_capacity(hosts.len());
        while let Some((_, i)) = ready.pop_first() {
            order.push(i);
            for &(j, weight) in &out[i] {
                hosts[j].level = hosts[j].level.max(hosts[i].level + weight);
                indegree[j] -= 1;
                if indegree[j] == 0 {
                    ready.insert((hosts[j].level, j));
                }
            }
        }
        debug_assert_eq!(order.len(), hosts.len(), "cycle in the start graph");

        Self {
            hosts,
            groups,
            jobs: jobs.get(),
            ungrouped_running: 0,
            order,
        }
    }

    /// Every chosen host in start priority order: the plan order of `Event::Started`.
    pub fn plan(&self) -> Vec<String> {
        self.order
            .iter()
            .map(|&i| self.hosts[i].name.clone())
            .collect()
    }

    /// The hosts to start now, in start order; from here on they count as running. Call it once
    /// before the first host and again after every [`Self::end`].
    pub fn start(&mut self) -> Vec<String> {
        let mut started = Vec::new();
        for &i in &self.order {
            let host = &self.hosts[i];
            if host.state != State::Pending
                || !host
                    .after
                    .iter()
                    .all(|&p| self.hosts[p].state == State::Ended)
            {
                continue;
            }
            match host.group {
                Some(g) => {
                    let group = &mut self.groups[g];
                    if group.members[group.head] != i || group.running >= group.concurrency {
                        continue;
                    }
                    group.head += 1;
                    group.running += 1;
                }
                None if self.ungrouped_running < self.jobs => self.ungrouped_running += 1,
                None => continue,
            }
            self.hosts[i].state = State::Running;
            started.push(self.hosts[i].name.clone());
        }
        started
    }

    /// Records that a host returned by [`Self::start`] ended; each such host ends once, and any
    /// other call panics. Unless it was verified, returns the hosts it blocks, sorted: the members of its group not yet started, and every host not yet started that
    /// waits for it or for a host it blocks (spec 15.9).
    pub fn end(&mut self, host: &str, outcome: &Outcome) -> Vec<String> {
        let i = self
            .hosts
            .binary_search_by(|h| h.name.as_str().cmp(host))
            .unwrap_or_else(|_| panic!("{host} is not a chosen host"));
        assert_eq!(
            self.hosts[i].state,
            State::Running,
            "{host} ended without starting"
        );
        self.hosts[i].state = State::Ended;
        match self.hosts[i].group {
            Some(g) => self.groups[g].running -= 1,
            None => self.ungrouped_running -= 1,
        }
        if *outcome == Outcome::Verified {
            return Vec::new();
        }
        let mut blocked = Vec::new();
        let mut stack = self.hosts[i].next.clone();
        if let Some(g) = self.hosts[i].group {
            stack.extend(&self.groups[g].members);
        }
        while let Some(j) = stack.pop() {
            if self.hosts[j].state == State::Pending {
                self.hosts[j].state = State::Blocked;
                blocked.push(self.hosts[j].name.clone());
                stack.extend(&self.hosts[j].next);
            }
        }
        blocked.sort();
        blocked
    }

    /// Every chosen host has ended or is blocked.
    pub fn done(&self) -> bool {
        self.hosts
            .iter()
            .all(|h| matches!(h.state, State::Ended | State::Blocked))
    }

    /// The order preview (spec 15.7): lanes are connected parts of the start graph, ordered by
    /// the name of the first host they show; layers are its topological levels. A layer holds the groups by
    /// name, then the hosts in no group; a group split by an outside `after` edge shows once per
    /// level its members reach.
    pub fn preview(&self) -> Preview {
        let mut lane_of = vec![None; self.hosts.len()];
        let mut lanes: Vec<Vec<usize>> = Vec::new();
        for root in 0..self.hosts.len() {
            if lane_of[root].is_some() {
                continue;
            }
            lane_of[root] = Some(lanes.len());
            let mut stack = vec![root];
            let mut lane = Vec::new();
            while let Some(i) = stack.pop() {
                lane.push(i);
                let neighbours = self.hosts[i].next.iter().chain(&self.hosts[i].after);
                let group_prev = self.hosts[i].group.and_then(|g| {
                    let members = &self.groups[g].members;
                    let pos = members.iter().position(|&m| m == i)?;
                    pos.checked_sub(1).map(|p| &members[p])
                });
                for &j in neighbours.chain(group_prev) {
                    if lane_of[j].is_none() {
                        lane_of[j] = Some(lanes.len());
                        stack.push(j);
                    }
                }
            }
            lanes.push(lane);
        }

        let mut lanes: Vec<Lane> = lanes
            .into_iter()
            .map(|lane| {
                let mut levels: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
                for &i in &lane {
                    levels.entry(self.hosts[i].level).or_default().push(i);
                }
                let layers = levels
                    .into_values()
                    .map(|layer| self.layer(&layer))
                    .collect();
                Lane { layers }
            })
            .collect();
        lanes.sort_by(|a, b| first_host(a).cmp(first_host(b)));
        Preview { lanes }
    }

    fn layer(&self, hosts: &[usize]) -> Vec<Stage> {
        let name = |&i: &usize| self.hosts[i].name.clone();
        let mut stages: Vec<Stage> = self
            .groups
            .iter()
            .filter_map(|group| {
                let members: Vec<String> = group
                    .members
                    .iter()
                    .filter(|m| hosts.contains(m))
                    .map(name)
                    .collect();
                (!members.is_empty()).then(|| Stage {
                    group: Some(group.name.clone()),
                    hosts: members,
                    concurrency: group.concurrency,
                })
            })
            .collect();
        let mut ungrouped: Vec<usize> = hosts
            .iter()
            .copied()
            .filter(|&i| self.hosts[i].group.is_none())
            .collect();
        if !ungrouped.is_empty() {
            ungrouped.sort_unstable();
            stages.push(Stage {
                group: None,
                hosts: ungrouped.iter().map(name).collect(),
                concurrency: self.jobs,
            });
        }
        stages
    }
}

fn first_host(lane: &Lane) -> &str {
    &lane.layers[0][0].hosts[0]
}

#[cfg(test)]
mod tests {
    use super::*;
    use Outcome::{Failed, Verified};

    fn policy(json: &str) -> Policy {
        serde_json::from_str(json).unwrap()
    }

    fn schedule(policy: &Policy, chosen: &[&str], jobs: usize) -> Schedule {
        Schedule::new(
            policy,
            chosen.iter().copied(),
            NonZeroUsize::new(jobs).unwrap(),
        )
    }

    fn failed() -> Outcome {
        Failed("switch-to-configuration switch failed".into())
    }

    #[test]
    fn hosts_in_no_group_run_up_to_jobs() {
        let mut s = schedule(&Policy::default(), &["web-a", "web-b", "web-c"], 2);
        assert_eq!(s.start(), ["web-a", "web-b"]);
        assert!(s.start().is_empty());
        assert!(s.end("web-b", &Verified).is_empty());
        assert_eq!(s.start(), ["web-c"]);
        s.end("web-a", &Verified);
        s.end("web-c", &Verified);
        assert!(s.done());
    }

    #[test]
    fn groups_do_not_count_against_jobs() {
        let p = policy(r#"{ "groups": { "nodes": { "members": [ "node-a", "node-b" ] } } }"#);
        let mut s = schedule(&p, &["node-a", "node-b", "web-a", "web-b"], 1);
        assert_eq!(s.start(), ["node-a", "web-a"]);
    }

    #[test]
    fn ready_hosts_start_by_level_then_name() {
        let p = policy(
            r#"{ "groups": { "dbs": { "members": [ "c-db", "z-db" ], "concurrency": 2 } },
                 "after": { "a-web": [ "z-db" ], "b-web": [ "c-db" ] } }"#,
        );
        let mut s = schedule(&p, &["a-web", "b-web", "c-db", "d-busy", "z-db"], 1);
        assert_eq!(s.plan(), ["c-db", "d-busy", "z-db", "a-web", "b-web"]);
        assert_eq!(s.start(), ["c-db", "d-busy", "z-db"]);
        for h in ["c-db", "z-db", "d-busy"] {
            s.end(h, &Verified);
        }
        assert_eq!(s.start(), ["a-web"]);
    }

    #[test]
    fn group_starts_members_in_order_up_to_concurrency() {
        let p = policy(
            r#"{ "groups": { "nodes": { "members": [ "node-c", "node-b", "node-a" ], "concurrency": 2 } } }"#,
        );
        let mut s = schedule(&p, &["node-a", "node-b", "node-c"], 8);
        assert_eq!(s.start(), ["node-c", "node-b"]);
        s.end("node-b", &Verified);
        assert_eq!(s.start(), ["node-a"]);
    }

    #[test]
    fn a_waiting_member_holds_back_the_members_after_it() {
        let p = policy(
            r#"{ "groups": { "nodes": { "members": [ "node-a", "node-b" ], "concurrency": 2 } },
                 "after": { "node-a": [ "db-a" ] } }"#,
        );
        let mut s = schedule(&p, &["db-a", "node-a", "node-b"], 8);
        assert_eq!(s.start(), ["db-a"]);
        s.end("db-a", &Verified);
        assert_eq!(s.start(), ["node-a", "node-b"]);
    }

    #[test]
    fn after_a_group_waits_for_every_member() {
        let p = policy(
            r#"{ "groups": { "db": { "members": [ "db-a", "db-b" ] },
                             "web": { "members": [ "web-a", "web-b" ], "concurrency": 2 } },
                 "after": { "web": [ "db" ] } }"#,
        );
        let mut s = schedule(&p, &["db-a", "db-b", "web-a", "web-b"], 8);
        assert_eq!(s.start(), ["db-a"]);
        s.end("db-a", &Verified);
        assert_eq!(s.start(), ["db-b"]);
        s.end("db-b", &Verified);
        assert_eq!(s.start(), ["web-a", "web-b"]);
    }

    #[test]
    fn hosts_not_chosen_hold_nothing_back() {
        let p = policy(
            r#"{ "groups": { "nodes": { "members": [ "node-a", "node-b", "node-c" ] } },
                 "after": { "web-a": [ "db-a" ] } }"#,
        );
        let mut s = schedule(&p, &["web-a", "node-a", "node-c"], 8);
        assert_eq!(s.start(), ["node-a", "web-a"]);
        s.end("node-a", &Verified);
        assert_eq!(s.start(), ["node-c"]);
    }

    #[test]
    fn after_edges_pass_through_hosts_not_chosen() {
        let p = policy(r#"{ "after": { "web-a": [ "db-a" ], "db-a": [ "store-a" ] } }"#);
        let mut s = schedule(&p, &["store-a", "web-a"], 8);
        assert_eq!(s.start(), ["store-a"]);
        s.end("store-a", &Verified);
        assert_eq!(s.start(), ["web-a"]);
    }

    #[test]
    fn a_failure_blocks_its_group_and_what_waits_for_it() {
        let p = policy(
            r#"{ "groups": { "nodes": { "members": [ "node-a", "node-b", "node-c" ], "concurrency": 2 } },
                 "after": { "web-a": [ "nodes" ], "web-b": [ "web-a" ], "cache-a": [ "node-b" ] } }"#,
        );
        let chosen = [
            "node-a", "node-b", "node-c", "web-a", "web-b", "cache-a", "mail-a",
        ];
        let mut s = schedule(&p, &chosen, 8);
        assert_eq!(s.start(), ["mail-a", "node-a", "node-b"]);
        assert_eq!(s.end("node-a", &failed()), ["node-c", "web-a", "web-b"]);
        assert!(s.start().is_empty());
        // node-b was running already: what waits only for it still runs.
        assert!(s.end("node-b", &Verified).is_empty());
        assert_eq!(s.start(), ["cache-a"]);
        s.end("cache-a", &Verified);
        s.end("mail-a", &Verified);
        assert!(s.done());
    }

    #[test]
    fn an_interrupted_host_blocks_what_waits_for_it() {
        let p = policy(r#"{ "after": { "web-a": [ "db-a" ] } }"#);
        let mut s = schedule(&p, &["db-a", "web-a"], 8);
        assert_eq!(s.start(), ["db-a"]);
        assert_eq!(s.end("db-a", &Outcome::Interrupted), ["web-a"]);
        assert!(s.done());
    }

    #[test]
    fn a_blocked_member_blocks_the_members_after_it() {
        let p = policy(
            r#"{ "groups": { "nodes": { "members": [ "node-a", "node-b" ] } },
                 "after": { "node-a": [ "db-a" ] } }"#,
        );
        let mut s = schedule(&p, &["db-a", "node-a", "node-b"], 8);
        assert_eq!(s.start(), ["db-a"]);
        assert_eq!(s.end("db-a", &failed()), ["node-a", "node-b"]);
        assert!(s.done());
    }

    fn stage(group: Option<&str>, hosts: &[&str], concurrency: usize) -> Stage {
        Stage {
            group: group.map(str::to_owned),
            hosts: hosts.iter().map(|h| (*h).to_owned()).collect(),
            concurrency,
        }
    }

    #[test]
    fn preview_of_the_spec_example() {
        // (node-a → node-b + builder-a) → web-a ‖ web-c
        let p = policy(
            r#"{ "groups": { "nodes": { "members": [ "node-a", "node-b" ] } },
                 "after": { "web-a": [ "nodes", "builder-a" ] } }"#,
        );
        let s = schedule(&p, &["node-a", "node-b", "builder-a", "web-a", "web-c"], 4);
        let lanes = vec![
            Lane {
                layers: vec![
                    vec![
                        stage(Some("nodes"), &["node-a", "node-b"], 1),
                        stage(None, &["builder-a"], 4),
                    ],
                    vec![stage(None, &["web-a"], 4)],
                ],
            },
            Lane {
                layers: vec![vec![stage(None, &["web-c"], 4)]],
            },
        ];
        assert_eq!(s.preview(), Preview { lanes });
    }

    #[test]
    fn preview_orders_lanes_by_their_first_host() {
        let p = policy(r#"{ "after": { "app-a": [ "z-db" ] } }"#);
        let s = schedule(&p, &["app-a", "m-host", "z-db"], 4);
        let preview = s.preview();
        let first: Vec<&str> = preview.lanes.iter().map(first_host).collect();
        assert_eq!(first, ["m-host", "z-db"]);
    }

    #[test]
    fn preview_splits_a_group_around_an_outside_edge() {
        let p = policy(
            r#"{ "groups": { "nodes": { "members": [ "node-a", "node-b" ] } },
                 "after": { "web-a": [ "node-a" ], "node-b": [ "web-a" ] } }"#,
        );
        let s = schedule(&p, &["node-a", "node-b", "web-a"], 4);
        let layers = vec![
            vec![stage(Some("nodes"), &["node-a"], 1)],
            vec![stage(None, &["web-a"], 4)],
            vec![stage(Some("nodes"), &["node-b"], 1)],
        ];
        assert_eq!(
            s.preview(),
            Preview {
                lanes: vec![Lane { layers }]
            }
        );
    }

    #[test]
    fn preview_links_through_hosts_not_chosen() {
        let p = policy(r#"{ "after": { "web-a": [ "db-a" ], "db-a": [ "store-a" ] } }"#);
        let s = schedule(&p, &["store-a", "web-a"], 4);
        let layers = vec![
            vec![stage(None, &["store-a"], 4)],
            vec![stage(None, &["web-a"], 4)],
        ];
        assert_eq!(
            s.preview(),
            Preview {
                lanes: vec![Lane { layers }]
            }
        );
        assert_eq!(
            schedule(&Policy::default(), &[], 4).preview(),
            Preview::default()
        );
    }

    /// xorshift64: enough randomness for test cases without a dependency.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    /// A valid policy: hosts have a random rank, unrelated to their names; group members are in
    /// rank order, and an `after` edge only points from higher ranks to lower ones, so the start
    /// graph has no cycle.
    fn random_case(rng: &mut Rng) -> (Policy, Vec<String>, usize) {
        let n = 1 + rng.below(10);
        let mut hosts: Vec<String> = (0..n).map(|h| format!("h{h}")).collect();
        for i in (1..n).rev() {
            hosts.swap(i, rng.below(i + 1));
        }
        let rank: BTreeMap<String, usize> = hosts
            .iter()
            .enumerate()
            .map(|(r, h)| (h.clone(), r))
            .collect();
        let mut p = Policy::default();
        for h in &hosts {
            let g = rng.below(4);
            if g < 3 {
                let concurrency = 1 + rng.below(3);
                p.groups
                    .entry(format!("g{g}"))
                    .or_insert_with(|| crate::apply::types::Group {
                        concurrency,
                        ..Default::default()
                    })
                    .members
                    .push(h.clone());
            }
        }
        let ranks = |name: &str| -> Vec<usize> {
            match p.groups.get(name) {
                Some(g) => g.members.iter().map(|m| rank[m]).collect(),
                None => vec![rank[name]],
            }
        };
        let names: Vec<String> = hosts
            .iter()
            .cloned()
            .chain(p.groups.keys().cloned())
            .collect();
        let mut after: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for _ in 0..rng.below(2 * n + 1) {
            let left = &names[rng.below(names.len())];
            let right = &names[rng.below(names.len())];
            if ranks(right).iter().max() < ranks(left).iter().min() {
                after.entry(left.clone()).or_default().push(right.clone());
            }
        }
        p.after = after;
        let chosen = hosts.into_iter().filter(|_| rng.below(3) > 0).collect();
        (p, chosen, 1 + rng.below(3))
    }

    /// Every host `host` waits for through `after` edges, at any depth, chosen or not.
    fn waits_for(p: &Policy, host: &str) -> BTreeSet<String> {
        let members = |name: &str| -> Vec<String> {
            p.groups
                .get(name)
                .map_or_else(|| vec![name.to_owned()], |g| g.members.clone())
        };
        let mut found = BTreeSet::new();
        let mut stack = vec![host.to_owned()];
        while let Some(x) = stack.pop() {
            for (left, rights) in &p.after {
                if members(left).contains(&x) {
                    for y in rights.iter().flat_map(|r| members(r)) {
                        if found.insert(y.clone()) {
                            stack.push(y);
                        }
                    }
                }
            }
        }
        found
    }

    #[test]
    fn random_policies_respect_limits_and_order_and_terminate() {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for _ in 0..3000 {
            let (p, chosen, jobs) = random_case(&mut rng);
            let mut s = Schedule::new(
                &p,
                chosen.iter().map(String::as_str),
                NonZeroUsize::new(jobs).unwrap(),
            );
            let group_of = |h: &str| {
                p.groups
                    .iter()
                    .find(|(_, g)| g.members.iter().any(|m| m == h))
            };
            let mut running: Vec<String> = Vec::new();
            let mut started = BTreeSet::new();
            let mut ended = BTreeSet::new();
            let mut not_verified = BTreeSet::new();
            let mut blocked = BTreeSet::new();
            let mut any_failed = false;
            let mut failed_groups = BTreeSet::new();
            for round in 0.. {
                assert!(round <= chosen.len(), "no progress: {p:?} {chosen:?}");
                for h in s.start() {
                    for y in waits_for(&p, &h) {
                        assert!(!chosen.contains(&y) || ended.contains(&y), "{h} before {y}");
                        assert!(!not_verified.contains(&y), "{h} after {y} failed");
                    }
                    if let Some((name, g)) = group_of(&h) {
                        assert!(
                            !failed_groups.contains(name),
                            "{h} after a failure in {name}"
                        );
                        let pos = g.members.iter().position(|m| *m == h).unwrap();
                        for earlier in &g.members[..pos] {
                            assert!(!chosen.contains(earlier) || started.contains(earlier));
                        }
                    }
                    assert!(started.insert(h.clone()) && !blocked.contains(&h));
                    running.push(h);
                }
                for (name, g) in &p.groups {
                    let n = running.iter().filter(|h| g.members.contains(h)).count();
                    assert!(n <= g.concurrency, "{name}: {n} running");
                }
                assert!(running.iter().filter(|h| group_of(h).is_none()).count() <= jobs);
                if running.is_empty() {
                    break;
                }
                let h = running.swap_remove(rng.below(running.len()));
                let outcome = match rng.below(10) {
                    0 | 1 => failed(),
                    2 => Outcome::Interrupted,
                    _ => Verified,
                };
                if outcome != Verified {
                    not_verified.insert(h.clone());
                    failed_groups.extend(group_of(&h).map(|(name, _)| name.clone()));
                    any_failed = true;
                }
                let newly = s.end(&h, &outcome);
                assert!(outcome != Verified || newly.is_empty());
                blocked.extend(newly);
                ended.insert(h);
            }
            assert!(s.done());
            assert_eq!(started.len() + blocked.len(), chosen.len());
            assert!(any_failed || blocked.is_empty());
        }
    }
}
