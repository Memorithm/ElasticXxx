//! ERM-06: avoid counting the same strict commit margin twice during planning.
//!
//! Share one round among all participants for one host and one observation.
//! Holds only debit this in-process planning budget. They do not reserve RAM,
//! prove host identity, cover other processes or grant permission to launch.
//! The caller owns measurement provenance, effective cgroup headroom and
//! live revalidation immediately before any separately authorized action.

pub mod fleet;

use super::RemoteOpsMemoryPressureWireV1;
use std::num::NonZeroU64;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// A failed planning check must leave the candidate outside the round.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryScreenErrorV1 {
    InvalidObservation,
    StrictLimitUnavailable,
    InvalidTimeWindow,
    Expired,
    InsufficientPhysicalMemory,
    InsufficientCommitHeadroom,
    AccountingUnavailable,
}

use MemoryScreenErrorV1 as Error;

#[derive(Debug)]
struct Budget {
    physical: u64,
    commit: u64,
}

/// A single non-renewable snapshot with independent physical and commit floors.
#[derive(Debug)]
pub struct StrictMemoryRoundV1 {
    expires: Instant,
    remaining: Mutex<Budget>,
}

/// Dropping this value returns both estimates to its original round only.
/// Keeping a hold past expiry cannot extend the observation's lifetime.
#[must_use = "keep this provisional hold while the candidate is in the plan"]
#[derive(Debug)]
pub struct PlanningHoldV1<'a> {
    round: &'a StrictMemoryRoundV1,
    demand: Budget,
}

impl StrictMemoryRoundV1 {
    /// Deduct each shared reserve once. Supply a local monotonic timestamp
    /// taken before sampling, never the time a delayed message arrived.
    ///
    /// # Errors
    /// Rejects inconsistent, non-strict, expired or future observations,
    /// unrepresentable deadlines and reserves exceeding the measured margins.
    pub fn new(
        sample: &RemoteOpsMemoryPressureWireV1,
        captured_at: Instant,
        max_age: Duration,
        physical_floor_kib: u64,
        commit_floor_kib: u64,
    ) -> Result<Self, Error> {
        let now = Instant::now();
        if captured_at > now || max_age.is_zero() {
            return Err(Error::InvalidTimeWindow);
        }
        let expires = captured_at
            .checked_add(max_age)
            .ok_or(Error::InvalidTimeWindow)?;
        if now >= expires {
            return Err(Error::Expired);
        }
        let margin = sample
            .validated_margin()
            .map_err(|_| Error::InvalidObservation)?
            .ok_or(Error::StrictLimitUnavailable)?;
        let physical = sample
            .mem_available_kib
            .checked_sub(physical_floor_kib)
            .ok_or(Error::InsufficientPhysicalMemory)?;
        let commit = u64::try_from(margin)
            .ok()
            .and_then(|n| n.checked_sub(commit_floor_kib))
            .ok_or(Error::InsufficientCommitHeadroom)?;
        Ok(Self {
            expires,
            remaining: Mutex::new(Budget { physical, commit }),
        })
    }

    /// Account for an additional candidate without altering the host.
    /// Both estimates are in KiB, excluding the shared reserves.
    ///
    /// # Errors
    /// An expired snapshot, poisoned lock or insufficient counter leaves
    /// both balances unchanged. Rejection never falls back to swap.
    pub fn try_hold(
        &self,
        physical_kib: NonZeroU64,
        commit_kib: NonZeroU64,
    ) -> Result<PlanningHoldV1<'_>, Error> {
        let mut budget = self
            .remaining
            .lock()
            .map_err(|_| Error::AccountingUnavailable)?;
        if Instant::now() >= self.expires {
            return Err(Error::Expired);
        }
        let demand = Budget {
            physical: physical_kib.get(),
            commit: commit_kib.get(),
        };
        let physical = budget
            .physical
            .checked_sub(demand.physical)
            .ok_or(Error::InsufficientPhysicalMemory)?;
        let commit = budget
            .commit
            .checked_sub(demand.commit)
            .ok_or(Error::InsufficientCommitHeadroom)?;
        *budget = Budget { physical, commit };
        Ok(PlanningHoldV1 {
            round: self,
            demand,
        })
    }
}

impl Drop for PlanningHoldV1<'_> {
    fn drop(&mut self) {
        // Each non-cloneable hold returns exactly its own prior debit.
        // A poisoned round permanently rejects new requests.
        if let Ok(mut budget) = self.round.remaining.lock() {
            budget.physical += self.demand.physical;
            budget.commit += self.demand.commit;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Barrier, thread};

    const AGE: Duration = Duration::from_secs(60);
    fn n(kib: u64) -> NonZeroU64 {
        NonZeroU64::new(kib).unwrap()
    }
    fn sample() -> RemoteOpsMemoryPressureWireV1 {
        serde_json::from_str(super::super::memory_pressure_tests::SAMPLE).unwrap()
    }

    fn round(s: &RemoteOpsMemoryPressureWireV1) -> Result<StrictMemoryRoundV1, Error> {
        StrictMemoryRoundV1::new(s, Instant::now(), AGE, 0, 0)
    }

    #[test]
    fn concurrent_dell_candidates_cannot_reuse_same_commit_margin() {
        let r = round(&sample()).unwrap();
        let barrier = Barrier::new(8);
        let winners = thread::scope(|scope| {
            let workers: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        let hold = r.try_hold(n(1_048_576), n(2_097_152));
                        barrier.wait(); // All attempts finish before any winner releases.
                        match hold {
                            Ok(_hold) => 1,
                            Err(Error::InsufficientCommitHeadroom) => 0,
                            Err(e) => panic!("unexpected rejection: {e:?}"),
                        }
                    })
                })
                .collect();
            workers.into_iter().map(|j| j.join().unwrap()).sum::<u32>()
        });
        assert_eq!(winners, 1);
        let _full = r.try_hold(n(78450076), n(3364488)).unwrap();
    }

    #[test]
    fn separate_floors_and_failed_attempts_do_not_leak_budget() {
        let r =
            StrictMemoryRoundV1::new(&sample(), Instant::now(), AGE, 78450056, 3364458).unwrap();
        let a = r.try_hold(n(12), n(9)).unwrap();
        assert_eq!(
            r.try_hold(n(8), n(22)).unwrap_err(),
            Error::InsufficientCommitHeadroom
        );
        assert_eq!(
            r.try_hold(n(9), n(21)).unwrap_err(),
            Error::InsufficientPhysicalMemory
        );
        let b = r.try_hold(n(8), n(21)).unwrap();
        drop(a);
        let _c = r.try_hold(n(12), n(9)).unwrap();
        drop(b);
        assert_eq!(
            r.try_hold(n(9), n(1)).unwrap_err(),
            Error::InsufficientPhysicalMemory
        );
    }

    #[test]
    fn invalid_timestamps_and_expiry_fail_closed() {
        let now = Instant::now();
        for (capture, ttl) in [(now + AGE, AGE), (now, Duration::ZERO)] {
            assert_eq!(
                StrictMemoryRoundV1::new(&sample(), capture, ttl, 0, 0).unwrap_err(),
                Error::InvalidTimeWindow
            );
        }
        if let Some(old) = now.checked_sub(AGE) {
            assert_eq!(
                StrictMemoryRoundV1::new(&sample(), old, AGE, 0, 0).unwrap_err(),
                Error::Expired
            );
        }
        let mut r = round(&sample()).unwrap();
        r.expires = now;
        assert_eq!(r.try_hold(n(1), n(1)).unwrap_err(), Error::Expired);
    }

    #[test]
    fn poisoned_accounting_stays_closed_after_release() {
        let r = round(&sample()).unwrap();
        let token = r.try_hold(n(1), n(1)).unwrap();
        let failed = std::panic::catch_unwind(|| {
            let _guard = r.remaining.lock().unwrap();
            panic!("simulated accounting failure");
        });
        assert!(failed.is_err());
        drop(token);
        assert_eq!(
            r.try_hold(n(1), n(1)).unwrap_err(),
            Error::AccountingUnavailable
        );
    }

    #[test]
    fn rejects_elevated_trust_nonstrict_and_negative_headroom() {
        let mut s = sample();
        s.admission_authorized = true;
        assert_eq!(round(&s).unwrap_err(), Error::InvalidObservation);
        s.admission_authorized = false;
        s.overcommit_mode = 1;
        assert_eq!(round(&s).unwrap_err(), Error::InvalidObservation);
        s.strict_commit_headroom_kib = None;
        assert_eq!(round(&s).unwrap_err(), Error::StrictLimitUnavailable);
        s.overcommit_mode = 2;
        s.committed_as_kib = s.commit_limit_kib + 1;
        s.strict_commit_headroom_kib = Some(-1);
        assert_eq!(round(&s).unwrap_err(), Error::InsufficientCommitHeadroom);
    }

    #[test]
    fn extreme_values_do_not_wrap() {
        let s = sample();
        assert_eq!(
            StrictMemoryRoundV1::new(&s, Instant::now(), AGE, 0, u64::MAX).unwrap_err(),
            Error::InsufficientCommitHeadroom
        );
        let r = round(&s).unwrap();
        assert_eq!(
            r.try_hold(n(u64::MAX), n(1)).unwrap_err(),
            Error::InsufficientPhysicalMemory
        );
        assert_eq!(
            r.try_hold(n(1), n(u64::MAX)).unwrap_err(),
            Error::InsufficientCommitHeadroom
        );
        let _full = r.try_hold(n(s.mem_available_kib), n(3364488)).unwrap();
    }
}

#[cfg(test)]
mod contention;
