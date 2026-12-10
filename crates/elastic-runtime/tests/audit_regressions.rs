//! Regression tests for the transactional-integrity audit (P1–P4).

use std::time::Instant;

use elastic_core::resource::{
    AdmissibleTransition, CapabilityRequirement, DimensionId, LogicalResourceId,
    ObservationSignalId, ResourceClassId, ResourceSpec,
};
use elastic_core::TransitionMechanism;
use elastic_eir::{
    lower, EirResource, PlanOutcome, PlanningContext, TransitionCandidate, TransitionPlanner,
};
use elastic_runtime::config::RuntimeMode;
use elastic_runtime::control_loop::reconcile_planning_context;
use elastic_runtime::reference_adapters::{TransactionalConcurrency, TransactionalRam};
use elastic_runtime::{
    Actuation, CommitRecord, InvariantCheck, Observation, ObservationSnapshot, Observer, Plan,
    RollbackRecord, Runtime, RuntimeConfig, RuntimeError, TransactionalActuator, ValidatedPlan,
    VerificationResult,
};

struct FixedTarget(u64);

impl TransitionPlanner for FixedTarget {
    fn propose_transition(&self, resource: &EirResource) -> PlanOutcome {
        let admitted = resource
            .transitions()
            .iter()
            .find(|admitted| admitted.capability_grounded())
            .expect("reference adapters declare one grounded transition");
        PlanOutcome::Candidate(TransitionCandidate::from_admitted(admitted).with_magnitude(self.0))
    }
}

struct NoObservations;

impl Observer for NoObservations {
    fn observe(&self) -> (PlanningContext, Vec<Observation>) {
        (PlanningContext::new(), Vec::new())
    }
}

fn apply_runtime() -> Runtime {
    let mut config = RuntimeConfig::default();
    config.mode = RuntimeMode::Apply;
    config.dry_run = false;
    Runtime::new(config)
}

/// Delegating actuator that lets the test inject behavior at chosen phases.
struct Wrapped<F> {
    inner: TransactionalRam,
    during_verify: F,
    tamper_prepared_target: bool,
}

impl<F: Fn() -> VerificationResult> TransactionalActuator for Wrapped<F> {
    fn name(&self) -> &str {
        self.inner.name()
    }
    fn validate(&self, plan: &Plan) -> Result<Vec<InvariantCheck>, RuntimeError> {
        self.inner.validate(plan)
    }
    fn prepare(&mut self, plan: &ValidatedPlan) -> Result<Actuation, RuntimeError> {
        let mut actuation = self.inner.prepare(plan)?;
        if self.tamper_prepared_target {
            actuation.target = actuation.target.map(|target| target + 1);
        }
        Ok(actuation)
    }
    fn actuate(&mut self, actuation: &Actuation) -> Result<(), RuntimeError> {
        self.inner.actuate(actuation)
    }
    fn verify(&self, _actuation: &Actuation) -> Result<VerificationResult, RuntimeError> {
        Ok((self.during_verify)())
    }
    fn commit(&mut self, actuation: &Actuation) -> Result<CommitRecord, RuntimeError> {
        self.inner.commit(actuation)
    }
    fn rollback(
        &mut self,
        actuation: &Actuation,
        verification: &VerificationResult,
    ) -> Result<RollbackRecord, RuntimeError> {
        self.inner.rollback(actuation, verification)
    }
    fn abort_prepared(&mut self, actuation: &Actuation, reason: &str) -> Result<(), RuntimeError> {
        // The runtime aborts with the actuation it refused; the adapter keyed
        // its state on the untampered target.
        let mut original = actuation.clone();
        if self.tamper_prepared_target {
            original.target = original.target.map(|target| target - 1);
        }
        self.inner.abort_prepared(&original, reason)
    }
}

#[test]
fn p1_failed_rollback_is_recoverable_instead_of_wedging_the_adapter() {
    let ram = TransactionalRam::new("ram", 1 << 20, 1024, 8192, 4096, None).unwrap();
    let ir = ram.ir().unwrap();
    let concurrent_user = ram.clone();
    let mut actuator = Wrapped {
        inner: ram.clone(),
        // Another clone legitimately uses the newly granted memory while the
        // transaction is in flight, then verification fails.
        during_verify: move || {
            concurrent_user.record_use(6000).unwrap();
            VerificationResult::Fail {
                detail: "injected".into(),
            }
        },
        tamper_prepared_target: false,
    };
    let error = apply_runtime()
        .cycle(&ir, &FixedTarget(8192), &NoObservations, &mut actuator)
        .unwrap_err();
    assert!(error.to_string().contains("rollback failed"));
    assert_eq!(ram.committed().unwrap(), 8192);

    // While the bytes are in use, recovery refuses and keeps the transaction.
    assert!(ram.recover_pending().is_err());
    let mut plain = ram.clone();
    let blocked = apply_runtime()
        .cycle(&ir, &FixedTarget(8192), &NoObservations, &mut plain)
        .unwrap_err();
    assert!(blocked.to_string().contains("recover_pending"));

    // Once the usage is released, recovery restores the pre-transaction state
    // and the adapter accepts new cycles again.
    ram.release_use(6000).unwrap();
    let record = ram.recover_pending().unwrap().unwrap();
    assert!(record.invariants_restored);
    assert_eq!(ram.committed().unwrap(), 4096);
    assert!(ram.recover_pending().unwrap().is_none());
    let resumed = apply_runtime()
        .cycle(&ir, &FixedTarget(2048), &NoObservations, &mut plain)
        .unwrap();
    assert!(resumed.commit.is_some());
    assert_eq!(ram.committed().unwrap(), 2048);
}

#[test]
fn p1_refused_preparation_is_aborted_and_does_not_block_later_cycles() {
    let ram = TransactionalRam::new("ram", 1 << 20, 1024, 8192, 4096, None).unwrap();
    let ir = ram.ir().unwrap();
    let mut tampering = Wrapped {
        inner: ram.clone(),
        during_verify: || VerificationResult::Pass,
        tamper_prepared_target: true,
    };
    let error = apply_runtime()
        .cycle(&ir, &FixedTarget(2048), &NoObservations, &mut tampering)
        .unwrap_err();
    assert!(error.to_string().contains("target mismatch"));
    assert!(!error.to_string().contains("aborting"));
    assert_eq!(ram.committed().unwrap(), 4096);
    assert!(ram.recover_pending().unwrap().is_none());

    let mut plain = ram.clone();
    let result = apply_runtime()
        .cycle(&ir, &FixedTarget(2048), &NoObservations, &mut plain)
        .unwrap();
    assert!(result.commit.is_some());
}

#[test]
fn p1_applied_transaction_cannot_be_aborted() {
    let ram = TransactionalRam::new("ram", 1 << 20, 1024, 8192, 4096, None).unwrap();
    let ir = ram.ir().unwrap();
    let mut actuator = ram.clone();
    let plan =
        elastic_runtime::plan::plan_with_context(&FixedTarget(2048), &ir, &PlanningContext::new());
    let checks = actuator.validate(&plan).unwrap();
    let validated = elastic_runtime::plan::validate_with_checks(plan, checks);
    let actuation = actuator.prepare(&validated).unwrap();
    actuator.actuate(&actuation).unwrap();
    assert!(actuator.abort_prepared(&actuation, "test").is_err());
    actuator
        .rollback(
            &actuation,
            &VerificationResult::Fail {
                detail: "test".into(),
            },
        )
        .unwrap();
    assert_eq!(ram.committed().unwrap(), 4096);
}

#[test]
fn p2_foreign_declaration_reusing_the_adapter_name_is_rejected() {
    let ram = TransactionalRam::new("ram", 1 << 20, 1024, 8192, 4096, None).unwrap();
    let spec = ResourceSpec::builder(
        ResourceClassId::CAPACITY_RESOURCE,
        LogicalResourceId::new("ram").unwrap(),
    )
    .allow(DimensionId::CAPACITY)
    .allow(DimensionId::RESIDENCY)
    .admit(AdmissibleTransition::new(
        TransitionMechanism::Reinterpret,
        DimensionId::CAPACITY,
    ))
    .require_capability(CapabilityRequirement::new(
        TransitionMechanism::Reinterpret,
        DimensionId::CAPACITY,
    ))
    .build()
    .unwrap();
    let foreign = lower(&spec).unwrap().resources()[0].clone();
    let mut actuator = ram.clone();
    let error = apply_runtime()
        .cycle(&foreign, &FixedTarget(8192), &NoObservations, &mut actuator)
        .unwrap_err();
    assert!(error.to_string().contains("fingerprint"));
    assert_eq!(ram.committed().unwrap(), 4096);
}

#[test]
fn p3_checks_come_from_the_adapter_declaration_with_specific_reasons() {
    let ram = TransactionalRam::new("ram", 1 << 20, 1024, 8192, 4096, None).unwrap();
    let ir = ram.ir().unwrap();
    let mut actuator = ram.clone();
    let result = apply_runtime()
        .cycle(&ir, &FixedTarget(8192), &NoObservations, &mut actuator)
        .unwrap();
    let checks = &result.plan.unwrap().invariant_checks;
    assert_eq!(checks.len(), ir.invariants().len());
    assert!(checks.iter().all(|check| check.holds
        && check
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("in-use"))));

    let workers = TransactionalConcurrency::new("workers", 8, 4).unwrap();
    let workers_ir = workers.ir().unwrap();
    let plan = elastic_runtime::plan::plan_with_context(
        &FixedTarget(2),
        &workers_ir,
        &PlanningContext::new(),
    );
    let checks = workers.validate(&plan).unwrap();
    assert!(checks.iter().all(|check| check.holds));
}

#[test]
fn p3_forged_validated_flag_is_not_trusted_by_reference_adapters() {
    let ram = TransactionalRam::new("ram", 1 << 20, 1024, 8192, 4096, None).unwrap();
    let ir = ram.ir().unwrap();
    let plan = Plan::new(
        ir.clone(),
        PlanningContext::new(),
        FixedTarget(2048).propose_transition(&ir),
        String::new(),
    );
    // A forged plan for a foreign declaration cannot be re-established.
    let spec = ResourceSpec::builder(
        ResourceClassId::CAPACITY_RESOURCE,
        LogicalResourceId::new("ram").unwrap(),
    )
    .allow(DimensionId::CAPACITY)
    .admit(AdmissibleTransition::new(
        TransitionMechanism::Reinterpret,
        DimensionId::CAPACITY,
    ))
    .require_capability(CapabilityRequirement::new(
        TransitionMechanism::Reinterpret,
        DimensionId::CAPACITY,
    ))
    .build()
    .unwrap();
    let foreign = lower(&spec).unwrap().resources()[0].clone();
    let forged_foreign = ValidatedPlan::new(
        Plan::new(
            foreign.clone(),
            PlanningContext::new(),
            FixedTarget(2048).propose_transition(&foreign),
            String::new(),
        ),
        Vec::new(),
        true,
    );
    let mut actuator = ram.clone();
    assert!(actuator.prepare(&forged_foreign).is_err());

    // A forged out-of-bounds target is refused before any state is reserved.
    let forged_bounds = ValidatedPlan::new(
        Plan::new(
            ir.clone(),
            PlanningContext::new(),
            FixedTarget(1 << 30).propose_transition(&ir),
            String::new(),
        ),
        Vec::new(),
        true,
    );
    assert!(actuator.prepare(&forged_bounds).is_err());
    assert!(ram.recover_pending().unwrap().is_none());

    // The legitimate plan still goes through: re-validation succeeds.
    let honest = ValidatedPlan::new(plan, Vec::new(), true);
    let actuation = actuator.prepare(&honest).unwrap();
    actuator.abort_prepared(&actuation, "test").unwrap();
    assert!(ram.recover_pending().unwrap().is_none());
}

struct ContradictoryObserver;

impl Observer for ContradictoryObserver {
    fn observe(&self) -> (PlanningContext, Vec<Observation>) {
        let unsupported =
            Observation::unsupported(ObservationSignalId::UTILIZATION, Instant::now());
        (
            PlanningContext::new()
                .observe(ObservationSignalId::UTILIZATION, 0.4)
                .observe(ObservationSignalId::custom("nan-signal").unwrap(), f64::NAN)
                .observe(ObservationSignalId::custom("derived").unwrap(), 0.99),
            vec![unsupported],
        )
    }
}

struct EchoPlanner;

impl TransitionPlanner for EchoPlanner {
    fn propose_transition(&self, _resource: &EirResource) -> PlanOutcome {
        PlanOutcome::NoCandidate
    }
    fn propose_transition_with_context(
        &self,
        _resource: &EirResource,
        context: &PlanningContext,
    ) -> PlanOutcome {
        PlanOutcome::InsufficientEvidence {
            detail: format!("{context:?}"),
        }
    }
}

#[test]
fn p4_planner_never_sees_values_contradicted_by_observation_evidence() {
    let ram = TransactionalRam::new("ram", 1 << 20, 1024, 8192, 4096, None).unwrap();
    let ir = ram.ir().unwrap();
    let mut actuator = ram.clone();
    let result = apply_runtime()
        .cycle(&ir, &EchoPlanner, &ContradictoryObserver, &mut actuator)
        .unwrap();
    let context = result.plan.unwrap().plan.context;
    assert_eq!(context.get(ObservationSignalId::UTILIZATION), None);
    assert_eq!(
        context.get(ObservationSignalId::custom("nan-signal").unwrap()),
        None
    );
    assert_eq!(
        context.get(ObservationSignalId::custom("derived").unwrap()),
        Some(0.99)
    );
    assert_eq!(
        result
            .events
            .iter()
            .filter(|event| event.details.contains("withheld planning value"))
            .count(),
        2
    );
}

#[test]
fn p4_reconciliation_keeps_values_backed_by_any_valid_observation() {
    let now = Instant::now();
    let snapshot = ObservationSnapshot::new(
        now,
        vec![
            Observation::unsupported(ObservationSignalId::UTILIZATION, now),
            Observation::new(ObservationSignalId::UTILIZATION, 0.5, now),
        ],
    );
    let (context, discarded) = reconcile_planning_context(
        PlanningContext::new().observe(ObservationSignalId::UTILIZATION, 0.5),
        &snapshot,
    );
    assert!(discarded.is_empty());
    assert_eq!(context.get(ObservationSignalId::UTILIZATION), Some(0.5));
}
