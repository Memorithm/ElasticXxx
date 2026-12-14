//! ERM-07. Within one plan, rank explicitly eligible hosts by the number of
//! remaining copies of the requested memory shape. No remote execution.
//! The caller owns identity verification, compatibility and scheduling.
use super::super::{RemoteOpsLimitObservationV2, RemoteOpsMemoryPressureWireV1};
use super::{MemoryScreenErrorV1, PlanningHoldV1, StrictMemoryRoundV1};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::num::NonZeroU64;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Unsigned input. System paths and credentials are not part of this format.
#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct RunnerMemoryWireV1 {
    schema: String,
    host: String,
    architecture: String,
    pressure: RemoteOpsMemoryPressureWireV1,
    cgroup_headroom_kib: RemoteOpsLimitObservationV2,
}

/// The expected identity comes from the caller's independent inventory.
/// Start the local clock before requesting an observation from the host.
#[derive(Clone, Copy, Debug)]
pub struct HostWindowV1<'a> {
    pub host: &'a str,
    pub architecture: &'a str,
    pub requested_at: Instant,
    pub max_age: Duration,
    pub physical_floor_kib: u64,
    pub commit_floor_kib: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FleetErrorV1 {
    IdentityMismatch,
    DuplicateHost,
    UnknownCgroupHeadroom,
    UnknownHost,
    NoEligibleHost,
    Memory(MemoryScreenErrorV1),
}

use FleetErrorV1 as Error;

/// One round per host. Share this instance across all planning threads.
/// A separate instance does not coordinate with this one.
#[derive(Default, Debug)]
pub struct MemoryFleetV1 {
    hosts: BTreeMap<String, StrictMemoryRoundV1>,
    selection: Mutex<()>,
}

#[must_use = "dropping the candidate returns its provisional planning budget"]
#[derive(Debug)]
pub struct HostCandidateV1<'a> {
    host: &'a str,
    _hold: PlanningHoldV1<'a>,
}

impl HostCandidateV1<'_> {
    /// This ID is a recommendation only. Revalidate live before any launch.
    #[must_use]
    pub fn host(&self) -> &str {
        self.host
    }
}

fn valid_name(name: &str) -> bool {
    (1..=63).contains(&name.len())
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_'))
}

impl MemoryFleetV1 {
    /// Register one reviewed observation. No replacement or implicit renewal.
    /// The physical reserve is subtracted from the tighter of host and cgroup.
    ///
    /// # Errors
    /// Invalid, non-strict, expired or duplicate observations cannot add capacity.
    pub fn register(
        &mut self,
        expected: HostWindowV1<'_>,
        wire: RunnerMemoryWireV1,
    ) -> Result<(), Error> {
        if wire.schema != "remoteops.runner-memory/v1"
            || !valid_name(expected.host)
            || !valid_name(expected.architecture)
            || expected.host != wire.host
            || expected.architecture != wire.architecture
        {
            return Err(Error::IdentityMismatch);
        }
        if self.hosts.contains_key(expected.host) {
            return Err(Error::DuplicateHost);
        }
        let mut round = StrictMemoryRoundV1::new(
            &wire.pressure,
            expected.requested_at,
            expected.max_age,
            expected.physical_floor_kib,
            expected.commit_floor_kib,
        )
        .map_err(Error::Memory)?;
        match wire.cgroup_headroom_kib {
            RemoteOpsLimitObservationV2::Unknown => return Err(Error::UnknownCgroupHeadroom),
            RemoteOpsLimitObservationV2::Unbounded => {}
            RemoteOpsLimitObservationV2::Limited { value } => {
                let cap = value
                    .checked_sub(expected.physical_floor_kib)
                    .ok_or(Error::Memory(
                        MemoryScreenErrorV1::InsufficientPhysicalMemory,
                    ))?;
                let b = round
                    .remaining
                    .get_mut()
                    .map_err(|_| Error::Memory(MemoryScreenErrorV1::AccountingUnavailable))?;
                b.physical = b.physical.min(cap);
            }
        }
        self.hosts.insert(wire.host, round);
        Ok(())
    }

    /// Diagnostic count for one memory shape, including outstanding holds.
    /// Zero means an observed shortage. Missing and stale data return errors.
    ///
    /// # Errors
    /// Unknown host, expired observation or unavailable accounting.
    pub fn remaining_copies(
        &self,
        host: &str,
        physical_kib: NonZeroU64,
        commit_kib: NonZeroU64,
    ) -> Result<u64, Error> {
        let round = self.hosts.get(host).ok_or(Error::UnknownHost)?;
        let budget = round
            .remaining
            .lock()
            .map_err(|_| Error::Memory(MemoryScreenErrorV1::AccountingUnavailable))?;
        if Instant::now() >= round.expires {
            return Err(Error::Memory(MemoryScreenErrorV1::Expired));
        }
        Ok((budget.physical / physical_kib.get()).min(budget.commit / commit_kib.get()))
    }

    /// Choose only among the caller's compatible host IDs. Prefer the largest
    /// number of remaining copies, then the lexicographically smallest ID.
    /// Each estimate is per candidate, independent of the shared floors.
    ///
    /// # Errors
    /// Refuses missing, stale and exhausted choices. A hold is acquired on
    /// exactly one host, after rechecking the deadline under its own lock.
    pub fn try_plan(
        &self,
        eligible: &[&str],
        physical_kib: NonZeroU64,
        commit_kib: NonZeroU64,
    ) -> Result<HostCandidateV1<'_>, Error> {
        let _selection = self
            .selection
            .lock()
            .map_err(|_| Error::Memory(MemoryScreenErrorV1::AccountingUnavailable))?;
        let mut choices = Vec::new();
        for (host, round) in &self.hosts {
            if !eligible.contains(&host.as_str()) {
                continue;
            }
            let copies = match self.remaining_copies(host, physical_kib, commit_kib) {
                Ok(n) => n,
                Err(Error::Memory(MemoryScreenErrorV1::Expired)) => continue,
                Err(error) => return Err(error),
            };
            if copies > 0 {
                choices.push((copies, host.as_str(), round));
            }
        }
        choices.sort_by_key(|&(copies, host, _)| (std::cmp::Reverse(copies), host));
        for (_, host, round) in choices {
            match round.try_hold(physical_kib, commit_kib) {
                Ok(hold) => return Ok(HostCandidateV1 { host, _hold: hold }),
                Err(MemoryScreenErrorV1::Expired) => continue,
                Err(error) => return Err(Error::Memory(error)),
            }
        }
        Err(Error::NoEligibleHost)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Barrier, thread};

    // Synthetic example from the producer, with neutral host names.
    const WIRE: &str = r#"{"schema":"remoteops.runner-memory/v1","host":"node-a","architecture":"aarch64","pressure":{"schema":"remoteops.memory-pressure/v1","trust":"unsigned_observation","admission_authorized":false,"mem_total_kib":1024,"mem_available_kib":512,"swap_total_kib":0,"swap_free_kib":0,"commit_limit_kib":700,"committed_as_kib":400,"overcommit_mode":2,"strict_commit_headroom_kib":300},"cgroup_headroom_kib":{"state":"limited","value":72}}"#;
    fn n(kib: u64) -> NonZeroU64 {
        NonZeroU64::new(kib).unwrap()
    }
    fn sample(host: &str) -> RunnerMemoryWireV1 {
        serde_json::from_str(&WIRE.replace("node-a", host)).unwrap()
    }
    fn window(host: &str) -> HostWindowV1<'_> {
        HostWindowV1 {
            host,
            architecture: "aarch64",
            requested_at: Instant::now(),
            max_age: Duration::from_secs(60),
            physical_floor_kib: 8,
            commit_floor_kib: 12,
        }
    }
    fn pair() -> MemoryFleetV1 {
        let mut f = MemoryFleetV1::default();
        for host in ["node-b", "node-a"] {
            f.register(window(host), sample(host)).unwrap();
        }
        f
    }

    #[test]
    fn ranking_reacts_to_holds_and_release_without_pooling_hosts() {
        let f = pair();
        let both = &["node-b", "node-a", "node-b"];
        assert_eq!(
            f.try_plan(both, n(65), n(1)).unwrap_err(),
            Error::NoEligibleHost
        );
        assert_eq!(
            f.try_plan(both, n(1), n(289)).unwrap_err(),
            Error::NoEligibleHost
        );
        assert_eq!(f.remaining_copies("node-b", n(32), n(144)), Ok(2));
        let a = f.try_plan(both, n(32), n(144)).unwrap();
        assert_eq!(a.host(), "node-a");
        let b = f.try_plan(both, n(32), n(144)).unwrap();
        assert_eq!(b.host(), "node-b");
        drop(a);
        assert_eq!(f.remaining_copies("node-a", n(32), n(144)), Ok(2));
        assert_eq!(f.remaining_copies("node-b", n(32), n(144)), Ok(1));
        assert_eq!(f.try_plan(both, n(32), n(144)).unwrap().host(), "node-a");
    }

    #[test]
    fn explicit_compatibility_and_expiry_precede_ranking() {
        let mut f = pair();
        assert_eq!(
            f.try_plan(&[], n(1), n(1)).unwrap_err(),
            Error::NoEligibleHost
        );
        assert_eq!(
            f.try_plan(&["node-b"], n(1), n(1)).unwrap().host(),
            "node-b"
        );
        f.hosts.get_mut("node-a").unwrap().expires = Instant::now();
        assert_eq!(
            f.remaining_copies("node-a", n(1), n(1)),
            Err(Error::Memory(MemoryScreenErrorV1::Expired))
        );
        assert_eq!(
            f.try_plan(&["node-a", "unknown"], n(1), n(1)).unwrap_err(),
            Error::NoEligibleHost
        );
        assert_eq!(
            f.try_plan(&["node-a", "node-b"], n(1), n(1))
                .unwrap()
                .host(),
            "node-b"
        );
    }

    #[test]
    fn unknown_and_unbounded_have_distinct_effects() {
        let mut f = MemoryFleetV1::default();
        let mut s = sample("node-a");
        s.cgroup_headroom_kib = RemoteOpsLimitObservationV2::Unknown;
        assert_eq!(
            f.register(window("node-a"), s),
            Err(Error::UnknownCgroupHeadroom)
        );
        assert_eq!(
            f.remaining_copies("node-a", n(1), n(1)),
            Err(Error::UnknownHost)
        );
        let mut s = sample("node-a");
        s.cgroup_headroom_kib = RemoteOpsLimitObservationV2::Unbounded;
        f.register(window("node-a"), s).unwrap();
        assert_eq!(f.remaining_copies("node-a", n(1), n(1)), Ok(288));
        assert_eq!(f.remaining_copies("node-a", n(504), n(1)), Ok(1));
        assert_eq!(f.remaining_copies("node-a", n(505), n(1)), Ok(0));
    }

    #[test]
    fn rejects_relabeling_duplicates_non_strict_and_invalid_inputs() {
        let mut f = MemoryFleetV1::default();
        let mut w = window("node-a");
        assert_eq!(
            f.register(w, sample("node-b")),
            Err(Error::IdentityMismatch)
        );
        w.architecture = "x86_64";
        assert_eq!(
            f.register(w, sample("node-a")),
            Err(Error::IdentityMismatch)
        );
        let elevated = serde_json::from_str(&WIRE.replace("false", "true")).unwrap();
        assert_eq!(
            f.register(window("node-a"), elevated),
            Err(Error::Memory(MemoryScreenErrorV1::InvalidObservation))
        );
        let advisory = serde_json::from_str(
            &WIRE
                .replace("mode\":2", "mode\":1")
                .replace("kib\":300", "kib\":null"),
        )
        .unwrap();
        assert_eq!(
            f.register(window("node-a"), advisory),
            Err(Error::Memory(MemoryScreenErrorV1::StrictLimitUnavailable))
        );
        for bad in [
            WIRE.replace("limited", "unbounded"),
            WIRE.replace("72", "null"),
            WIRE.replace("host\":", "extra\":1,\"host\":"),
        ] {
            assert!(serde_json::from_str::<RunnerMemoryWireV1>(&bad).is_err());
        }
        f.register(window("node-a"), sample("node-a")).unwrap();
        assert_eq!(
            f.register(window("node-a"), sample("node-a")),
            Err(Error::DuplicateHost)
        );
    }

    #[test]
    fn sixteen_simultaneous_candidates_cannot_multiply_two_host_budgets() {
        let f = pair();
        let barrier = Barrier::new(16);
        let counts = thread::scope(|ctx| {
            let workers: Vec<_> = (0..16)
                .map(|_| {
                    ctx.spawn(|| {
                        let result = f.try_plan(&["node-b", "node-a"], n(32), n(144));
                        barrier.wait();
                        match result {
                            Ok(h) if h.host() == "node-a" => 0,
                            Ok(h) if h.host() == "node-b" => 1,
                            Err(Error::NoEligibleHost) => 2,
                            other => panic!("unexpected: {other:?}"),
                        }
                    })
                })
                .collect();
            let mut counts = [0; 3];
            for worker in workers {
                counts[worker.join().unwrap()] += 1;
            }
            counts
        });
        assert_eq!(counts, [2, 2, 12]);
        for host in ["node-b", "node-a"] {
            assert_eq!(f.remaining_copies(host, n(32), n(144)), Ok(2));
        }
    }

    // ERM-09. Reconstruct both balances from the live candidates, independently
    // of ordering, including a candidate carried over from the previous wave.
    #[test]
    fn mixed_contention_preserves_both_balances_across_128_waves() {
        let f = pair();
        let hosts = ["node-a", "node-b"];
        let mut live = Vec::new();
        let mut accepted = 0;
        for wave in 0..128 {
            let results = thread::scope(|ctx| {
                // Start with selection locked so a fast worker cannot finish
                // before all contenders have been spawned.
                let gate = f.selection.lock().unwrap();
                let mut workers = Vec::new();
                for worker in 0..16 {
                    let i = worker + wave;
                    let (ram, commit) =
                        [(1, 200), (40, 1), (12, 72), (8, 24), (65, 1), (1, 289)][i % 6];
                    let eligible = match (worker + wave / 3) % 4 {
                        0 => &hosts[..1],
                        1 => &hosts[1..],
                        _ => &hosts[..],
                    };
                    let fleet = &f;
                    workers.push(ctx.spawn(move || {
                        (
                            eligible,
                            ram,
                            commit,
                            fleet.try_plan(eligible, n(ram), n(commit)),
                        )
                    }));
                }
                drop(gate);
                workers
                    .into_iter()
                    .map(|w| w.join().unwrap())
                    .collect::<Vec<_>>()
            });
            let mut denied = Vec::new();
            for (eligible, ram, commit, result) in results {
                match result {
                    Ok(candidate) => {
                        assert!(eligible.contains(&candidate.host()));
                        live.push((candidate, ram, commit));
                        accepted += 1;
                    }
                    Err(Error::NoEligibleHost) => denied.push((eligible, ram, commit)),
                    Err(e) => panic!("unexpected failure in wave {wave}: {e:?}"),
                }
            }
            // No releases during the wave. A rejected request must still be
            // impossible on every compatible host once the wave completes.
            for host in hosts {
                let (mut ram, mut commit) = (64_u64, 288_u64);
                for (candidate, r, c) in &live {
                    if candidate.host() == host {
                        ram = ram.checked_sub(*r).expect("physical oversubscription");
                        commit = commit.checked_sub(*c).expect("commit oversubscription");
                    }
                }
                let actual = f.hosts[host].remaining.lock().unwrap();
                assert_eq!((actual.physical, actual.commit), (ram, commit));
                for (eligible, r, c) in &denied {
                    assert!(!eligible.contains(&host) || *r > ram || *c > commit);
                }
            }
            assert!(!live.is_empty() && !denied.is_empty());
            // Retain a different candidate, returning the others immediately.
            live.reverse();
            live.truncate(1);
        }
        drop(live);
        for host in hosts {
            let budget = f.hosts[host].remaining.lock().unwrap();
            assert_eq!((budget.physical, budget.commit), (64, 288));
        }
        eprintln!(
            "ERM-09 synthetic: {accepted} candidates, {} rejections",
            2048 - accepted
        );
    }
}
