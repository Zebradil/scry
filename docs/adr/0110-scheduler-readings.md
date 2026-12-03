# Scheduler readings

Spec 15.5, 15.7, 15.8 and 15.9 leave some cases of the scheduler open. These readings fill them;
the tests in `apply::schedule` pin them.

## Starting

- **Hosts not chosen are bridged.** `after.X = [ Y ]` with Y not chosen (unchecked, unchanged,
  offline, not selected) does not hold X back, but Y's own `after` entries do: with
  `after.web-a = [ db-a ]`, `after.db-a = [ store-a ]` and only `web-a` and `store-a` chosen,
  `web-a` starts after `store-a` ends. An unchanged database between a web host and its storage
  does not cancel the order the operator wrote. Bridging follows `after` edges only, not the
  group order of a host that is not chosen.
- **Group order skips members not chosen**: of members `[ a, b, c ]` with `b` unchecked, `c` is
  the next member after `a`.
- **A waiting member holds back the members after it**, since each starts no earlier than the one
  before it, even when the group's concurrency leaves room.
- **`--jobs` counts only hosts in no group**; group members count against their group's
  concurrency alone (15.1, 15.8).
- **Start priority**: when more hosts are ready than `--jobs` allows, lower topological levels
  start first; within a level, a member before the next one of its group, else name order.

## Failure

- A failed host blocks every member of its group not yet started, and every host not yet started
  that waits for it by `after` (a group named in `after` waits for each member) or for a host it
  blocks, at any depth. A blocked member blocks the members after it.
- Propagation stops at hosts already started. A group member started beside the failed one
  (concurrency above 1) runs on, and a host whose `after` names only that member still starts once
  it ends: "its group" in 15.9 is read as `after` naming the group itself.
- Every blocked host is reported `blocked by` the failed host, not the blocked host between them.

## Order preview

- **Layers** are levels in the start graph of the chosen hosts, with bridged `after` edges counting
  one level and group order counting none: group order is start-to-start, so a group with no
  outside edge between its members is one stage, as the example in 15.7 shows.
- **A group split by an outside edge** (`after.web-a = [ node-a ]`, `after.node-b = [ web-a ]`, both
  nodes in one group) shows once per level its members reach: `node-a → web-a → node-b`.
- **Order**: lanes by the name of the first host they show; within a layer, groups by name, then
  one stage of the hosts in no group, by name, with `--jobs` as its concurrency. Only a group with
  concurrency 1 renders as `a → b`; the stage of hosts in no group always renders as `a, b`.

## Considered options

- **Dropping an `after` edge to a host not chosen, with no bridging**: the literal reading of 15.8,
  but it loses the order between chosen hosts that the policy implies.
- **Blocking through started hosts**: would stop a host whose `after` names a member that started
  before the failure and was then verified.
- **One stage per group, levels on groups**: the start graph of hosts has no cycle, but the graph of
  groups can (the split example above), and its levels would not be defined.
