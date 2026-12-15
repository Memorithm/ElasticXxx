# ERM-07 · Screen eligible hosts for a shared memory plan

The `remoteops_inventory::coordinated::fleet` module consumes the
[RemoteOps v1 runner envelope](https://github.com/Memorithm/RemoteOps/blob/5a18394e2fb975e320a5a24883aa436d5ff95958/ops/erm/README.md)
and builds on [the single-host round](erm06-strict-memory.md).
It does not dispatch, migrate or retry jobs.

1. The caller verifies the source and establishes a unique, canonical host ID and architecture independently. Record the local monotonic time **before** requesting each sample. Do not assign a fresh timestamp to historical output.
2. Register each observation once per fleet. A missing cgroup margin, inconsistent counters, a stale response or a non-strict commit mode cannot establish a budget. Keep rejected hosts outside the set. Do not register separate runner aliases for the same physical host.
3. For each task, pass the subset already cleared by the task owner for architecture, hardware, software, trust and data locality. An empty set offers no candidates. The adapter never broadens that set.
4. Keep each returned candidate alive while its estimated demand belongs to the plan. Dropping the candidate returns its two debits. At execution time independently recheck the actual target unit, source age, outstanding reservations, activity and authorization. Discard the plan when its observations expire.

## Ranking

Compute each physical budget as the smaller of available RAM and the visible cgroup margin, less the physical floor. Explicitly unlimited cgroups leave RAM as the ceiling. The commit budget is the strict signed margin less its own floor. Subtract outstanding estimates from each corresponding budget.

For nonzero demands in KiB the score is the smaller integer quotient of remaining physical and commit budgets by their respective demands. Select the greatest positive score, breaking ties by ascending host ID. Contenders share one instance. Selection is serialized and the chosen round rechecks its deadline under its own lock. Concurrent returns can improve a score after it was read. A score describes a point in the plan and never certifies placement or physical capacity.

## Reproduction

The test starts two synthetic hosts with 64 KiB of physical and 288 KiB of commit budget each after reserves. Sixteen workers contend for 32 KiB of RAM and 144 KiB of commit each. A barrier keeps all responses alive until every request has been evaluated. The expected distribution is two provisional candidates per host and twelve rejections. Both budgets must fully recover afterward.

```sh
cargo +1.89.0 test --locked -p memorithm-elastic-adapters --lib remoteops_inventory::coordinated::fleet
```

Actual runner observations remain in the private control plane. Separate processes, hidden cgroup ancestors, overlapping rounds, uncoordinated allocators and changes between observation and execution are outside this model.

## ERM-09 · Mixed contention replay

Run the synthetic planning test with Rust 1.89 from the repository root.

```sh
cargo +1.89.0 test --locked -p memorithm-elastic-adapters --lib mixed_contention -- --nocapture
```

The test issues 128 waves of 16 requests against the same two synthetic hosts.
The eligible set varies between one and both hosts. Requests include
RAM-heavy, commit-heavy and oversized pairs. One candidate survives each
wave. After each batch the test independently subtracts all live estimates
from each initial budget, checks both counters and verifies that every
rejection still lacks room on all eligible hosts. Both counters must recover
exactly after the final release. The number of successful requests depends
on thread order and is diagnostic only. This exercises the planner within
one process. No job is dispatched and the requested memory is never allocated.
