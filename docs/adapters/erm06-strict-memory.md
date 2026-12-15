# ERM-06 · Concurrent planning against one strict memory observation

A caller shares one `remoteops_inventory::coordinated::StrictMemoryRoundV1`
across candidates for the same host, observation and planning pass. The
existing single-demand method remains available. Repeating that method alone
does not account for other candidates.

1. Record a local monotonic time **before** collecting the [ERM-01 observation](https://github.com/Memorithm/RemoteOps/blob/f83df0435d6503a99d1b5da040a61c19d28f5991/docs/ERM01_MEMORY_PRESSURE.md).
   Reject evidence from another host or with unknown age. The unsigned wire
   does not establish either fact. Never retimestamp an old record.
2. Construct a round with a positive maximum age and independent shared
   physical and commit reserves in KiB. Subtract each reserve once. No swap
   is credited. Modes 0 and 1 supply no strict margin.
3. Call `try_hold` with both nonzero estimates for each candidate. A single
   mutex protects both balances. Keep each returned hold alive until the
   candidate is withdrawn or the entire plan is discarded. Dropping it
   restores both estimates, including after an early return.
4. Discard expired plans. Before scheduling or acting, the host authority
   must independently validate identity, freshness, cgroup headroom,
   outstanding leases and current availability. This API has no launch
   operation, cross-process exclusion or physical allocation.

## Reproduction

The [RemoteOps sample](https://github.com/Memorithm/RemoteOps/blob/f83df0435d6503a99d1b5da040a61c19d28f5991/docs/ERM01_MEMORY_PRESSURE.md)
from 6 December 2026 has 78,450,076 KiB available and a strict margin of
201,101,912 − 197,737,424 = 3,364,488 KiB. With zero shared floors, a
candidate requiring 1,048,576 KiB of available RAM and 2,097,152 KiB of
commit fits individually. Two such candidates need 4,194,304 KiB of commit.
The test holds all eight concurrent results at a barrier and requires
exactly one success. After all threads return, the entire initial budget
must fit again. No host memory is reserved by the test.

```sh
cargo +1.89.0 test --locked -p memorithm-elastic-adapters remoteops_inventory
```

## Contention regression

The mixed test replays the same counters with shared reserves leaving
8 GiB of physical budget and 3 GiB of commit. Thirty-two threads submit
different estimates in each of 1,024 cycles. All holds coexist at a barrier
while independent counters check both bounds. After release the entire
budget must fit in one hold. Winner counts depend on thread scheduling.
This tests 32,768 simulated requests within one process and establishes
no host-level capacity, throughput or cross-process guarantee.

```sh
cargo +1.89.0 test --locked -p memorithm-elastic-adapters --lib mixed_demands_never_overdraw -- --nocapture
```
