# Changelog

This changelog records the public release line of ElasticXxx. It does not by itself authorize publication to any package registry.

## Unreleased — crates.io packaging readiness (publication still unauthorized)

### Transactional integrity (audit fixes)

- `TransactionalActuator::abort_prepared` (default no-op): `Runtime::cycle` now releases a prepared transaction it refuses after `prepare`, instead of leaving the adapter blocked.
- `TransactionalRam` / `TransactionalConcurrency`: plans are bound to the adapter's own declaration by structural fingerprint (not only by logical name); invariant checks are reported per invariant of the adapter's own declaration, and an unenforced invariant kind is reported as failing; `prepare` re-establishes validation instead of trusting `ValidatedPlan::validated`; a transaction whose rollback failed stays pending and is resolved with the new `recover_pending()` (also on `ConfiguredResource`).
- `Runtime::cycle` withholds non-finite or evidence-contradicted planning values (`control_loop::reconcile_planning_context`, `collect_reconciled_observations`) and reports each as an event.
- `ObservationThresholdPredicate` returns `Unknown` when the planning value differs from the observation that proves its freshness.
- `RamBudget::new` rejects a `max` that does not fit `usize`, removing a silent truncation on 32-bit targets.
- README documents which layer implements each control-loop step and the current limits (attested invariant checks, unused objectives in runtime planners, in-process-only actuators).

### Packaging

- Facade crate README at `crates/elastic/README.md` for the `memorithm-elastic` package.
- Shared crates.io metadata (homepage, keywords, categories) plus per-package docs.rs documentation URLs on all eight registry-visible packages; `publish = false` retained.
- Dry-run rehearsal script `scripts/rehearse_crates_io_publish.sh` (name recheck, leaf `cargo package`, archive inspection; never `cargo publish`).
- Fresh point-in-time crates.io recheck for all eight `memorithm-elastic*` names recorded in `docs/release/REGISTRY-NAME-AUDIT.md` (`2026-09-21T13:34:02Z`); no ownership claim.

### Still blocked for real publication

- Explicit release authority; dependency-order registry publish; non-leaf archive inspection; clean registry downstream install; release-time name recheck.

## 0.1.0 — release-candidate metadata freeze (2026-09-19)

### Public contract

- The supported Rust user boundary is the `elastic` crate, packaged for the selected public registry topology as `memorithm-elastic`.
- Registry-visible implementation packages use the `memorithm-elastic-{core,language-syntax,macros,eir,adapters,runtime,kv}` package identities while preserving their existing Rust crate names.
- The declared MSRV is Rust 1.89.
- Repository-owned code remains under the repository's PolyForm Noncommercial 1.0.0 terms, with commercial licensing handled separately as documented in `LICENSING.md`.

### Qualification boundary

- Boolean-elasticity BE0 through BE14 are recorded as completed in the off-main execution roadmap; BE15 productization remains active.
- This freeze records version/changelog/release-note intent only. It does not publish or reserve a crate, authorize registry publication, establish registry ownership, or turn any benchmark observation into a performance claim.
- Release-time registry-name recheck, dependency-order publication prerequisites, non-leaf archive inspection, a clean registry downstream install, and exact release-commit CI/packageability remain unresolved gates.
