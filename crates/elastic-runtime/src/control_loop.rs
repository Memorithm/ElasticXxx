//! Control-loop primitives.

use crate::error::RuntimeError;
use crate::forecast::{CurrentStateForecaster, Forecast, Forecaster};
use crate::observation::{ObservationSnapshot, Observer};
use crate::plan::{plan_with_context, Plan};
use elastic_core::resource::ObservationSignalId;
use elastic_eir::{EirResource, PlanningContext, TransitionPlanner};
use std::time::Instant;

/// Collect one observation snapshot and its exact planner-facing context.
///
/// The context is reconciled with the snapshot (see
/// [`reconcile_planning_context`]); the list of discarded entries is dropped.
/// Use [`collect_reconciled_observations`] to audit what was discarded.
#[must_use]
pub fn collect_observations<O: Observer>(observer: &O) -> (PlanningContext, ObservationSnapshot) {
    let (context, snapshot, _discarded) = collect_reconciled_observations(observer);
    (context, snapshot)
}

/// One planner-facing context entry removed during reconciliation.
#[derive(Clone, Debug, PartialEq)]
pub struct DiscardedContextEntry {
    /// The signal whose value was withheld from the planner.
    pub signal: ObservationSignalId,
    /// The value the observer supplied.
    pub value: f64,
    /// Why the value was withheld.
    pub reason: &'static str,
}

/// Collect one observation snapshot and a planner-facing context reconciled
/// with it, plus every context entry that was withheld from the planner.
#[must_use]
pub fn collect_reconciled_observations<O: Observer>(
    observer: &O,
) -> (
    PlanningContext,
    ObservationSnapshot,
    Vec<DiscardedContextEntry>,
) {
    let (context, observations) = observer.observe();
    let snapshot = ObservationSnapshot::new(Instant::now(), observations);
    let (context, discarded) = reconcile_planning_context(context, &snapshot);
    (context, snapshot, discarded)
}

/// Withhold planner-facing values that the observation evidence contradicts.
///
/// [`Observer::observe`] returns the planning context and the observations as
/// two independent values. This function enforces the documented contract
/// that unsupported telemetry never reaches a planner:
///
/// - non-finite values (`NaN`, `±∞`) are always withheld;
/// - a value is withheld when the snapshot carries observations for the same
///   signal but none of them is valid with a finite value.
///
/// Context entries for signals that have no observation at all are kept:
/// some observers expose derived planner inputs without a raw reading.
#[must_use]
pub fn reconcile_planning_context(
    context: PlanningContext,
    snapshot: &ObservationSnapshot,
) -> (PlanningContext, Vec<DiscardedContextEntry>) {
    let mut kept = PlanningContext::new();
    let mut discarded = Vec::new();
    for (signal, value) in context.iter() {
        let reason = if !value.is_finite() {
            Some("non-finite planning value")
        } else {
            let mut matching = snapshot
                .observations
                .iter()
                .filter(|observation| observation.signal() == signal)
                .peekable();
            let observed = matching.peek().is_some();
            let has_valid = matching
                .any(|observation| observation.is_valid() && observation.value().is_finite());
            (observed && !has_valid)
                .then_some("signal has only invalid or unsupported observations")
        };
        match reason {
            Some(reason) => discarded.push(DiscardedContextEntry {
                signal: signal.clone(),
                value,
                reason,
            }),
            None => kept = kept.observe(signal.clone(), value),
        }
    }
    (kept, discarded)
}

/// Observe, forecast, and run one deterministic planning step.
pub fn observe_forecast_and_plan<P, O, F>(
    planner: &P,
    resource: &EirResource,
    observer: &O,
    forecaster: &F,
) -> Result<(ObservationSnapshot, Forecast, Option<Plan>), RuntimeError>
where
    P: TransitionPlanner,
    O: Observer,
    F: Forecaster,
{
    let (current, snapshot) = collect_observations(observer);
    let forecast = forecaster.forecast(&snapshot, &current)?;
    let plan = if forecast.is_available() {
        forecast
            .planning_context()
            .map(|context| plan_with_context(planner, resource, context))
    } else {
        None
    };
    Ok((snapshot, forecast, plan))
}

/// Observe a resource and run one planning step through the explicit forecast
/// boundary using the zero-horizon compatibility forecaster.
pub fn observe_and_plan<P: TransitionPlanner, O: Observer>(
    planner: &P,
    resource: &EirResource,
    observer: &O,
) -> Result<(ObservationSnapshot, Plan), RuntimeError> {
    let (snapshot, _forecast, plan) =
        observe_forecast_and_plan(planner, resource, observer, &CurrentStateForecaster)?;
    let plan = plan.ok_or_else(|| {
        RuntimeError::planning("current-state forecaster unexpectedly produced no planning context")
    })?;
    Ok((snapshot, plan))
}

/// Run a single planning cycle and return only the plan.
///
/// This compatibility helper performs no validation or actuation.
pub fn run_planning_cycle<P: TransitionPlanner, O: Observer>(
    planner: &P,
    resource: &EirResource,
    observer: &O,
) -> Result<Plan, RuntimeError> {
    observe_and_plan(planner, resource, observer).map(|(_, plan)| plan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forecast::{ForecastStatus, Forecaster};
    use crate::observation::{Observation, ObservationSource};
    use elastic_core::resource::ObservationSignalId;
    use elastic_eir::FirstGroundedPlanner;
    use std::time::Duration;

    struct TestObserver;

    impl Observer for TestObserver {
        fn observe(&self) -> (PlanningContext, Vec<Observation>) {
            let observation = Observation::from_source(
                ObservationSource::runtime("test"),
                ObservationSignalId::UTILIZATION,
                0.5,
                Instant::now(),
            );
            (
                PlanningContext::new().observe(ObservationSignalId::UTILIZATION, 0.5),
                vec![observation],
            )
        }
    }

    struct UnsupportedForecaster;

    impl Forecaster for UnsupportedForecaster {
        fn forecast(
            &self,
            _observations: &ObservationSnapshot,
            _current: &PlanningContext,
        ) -> Result<Forecast, RuntimeError> {
            Ok(Forecast::unsupported(
                Duration::from_secs(1),
                "test-unsupported",
                "forecast unavailable",
            ))
        }
    }

    struct InconsistentUnsupportedForecaster;

    impl Forecaster for InconsistentUnsupportedForecaster {
        fn forecast(
            &self,
            _observations: &ObservationSnapshot,
            _current: &PlanningContext,
        ) -> Result<Forecast, RuntimeError> {
            Ok(Forecast {
                status: ForecastStatus::Unsupported,
                context: Some(
                    PlanningContext::new().observe(ObservationSignalId::UTILIZATION, 1.0),
                ),
                horizon: Duration::from_secs(1),
                method: "malformed-test".to_owned(),
                confidence: None,
                detail: Some("unsupported status must dominate stray context".to_owned()),
            })
        }
    }

    #[test]
    fn collect_observations_preserves_context_and_evidence() {
        let (context, snapshot) = collect_observations(&TestObserver);

        assert_eq!(context.get(ObservationSignalId::UTILIZATION), Some(0.5));
        assert_eq!(snapshot.len(), 1);
        assert!(snapshot.all_signals_valid);
    }

    #[test]
    fn observe_and_plan_uses_forecast_boundary() {
        let resource = crate::RuntimeConfig::default().ir_resource;
        let (snapshot, plan) = observe_and_plan(&FirstGroundedPlanner, &resource, &TestObserver)
            .expect("observation, forecast, and planning should succeed");

        assert_eq!(snapshot.len(), 1);
        assert_eq!(
            plan.context.get(ObservationSignalId::UTILIZATION),
            Some(0.5)
        );
    }

    #[test]
    fn unsupported_forecast_never_fabricates_a_plan() {
        let resource = crate::RuntimeConfig::default().ir_resource;
        let (_snapshot, forecast, plan) = observe_forecast_and_plan(
            &FirstGroundedPlanner,
            &resource,
            &TestObserver,
            &UnsupportedForecaster,
        )
        .expect("unsupported forecast is an explicit outcome, not a runtime error");

        assert_eq!(forecast.status, ForecastStatus::Unsupported);
        assert!(plan.is_none());
    }

    #[test]
    fn unavailable_status_dominates_stray_forecast_context() {
        let resource = crate::RuntimeConfig::default().ir_resource;
        let (_snapshot, forecast, plan) = observe_forecast_and_plan(
            &FirstGroundedPlanner,
            &resource,
            &TestObserver,
            &InconsistentUnsupportedForecaster,
        )
        .expect("malformed unavailable forecast must fail closed without a plan");

        assert_eq!(forecast.status, ForecastStatus::Unsupported);
        assert!(forecast.planning_context().is_some());
        assert!(plan.is_none());
    }
}
