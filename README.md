# ElasticXxx

**ElasticXxx** is a typed Rust programming model and runtime for **adaptive computational resources**: applications declare invariants, elastic dimensions, and objectives; the runtime runs a fail-closed control loop (`OBSERVE → FORECAST → PLAN → VALIDATE → ACT → VERIFY → COMMIT / ROLLBACK`; see [current guarantees](#what-the-code-currently-guarantees-and-what-it-does-not) for which layer implements each step).

The supported public Rust boundary is the [`elastic`](crates/elastic) facade (registry package name `memorithm-elastic`). Prefer that crate over implementation packages.

The project still asks a deliberately broad systems question—whether heterogeneous resources can be treated as constrained adaptive state spaces—while shipping a usable 0.1.x library surface. No scientific novelty or production performance claim follows from the existence of that surface.

## Core idea

Application code should primarily describe:

- what must remain true (**invariants / semantic contracts**),
- what may change (**elastic dimensions**),
- what the application wants to optimize (**objectives**).

The Elastic runtime is responsible for selecting and applying admissible resource-management mechanisms.

A provisional control loop is:

```text
OBSERVE
   ↓
FORECAST
   ↓
PLAN
   ↓
VALIDATE
   ↓
ACT
   ↓
VERIFY
   ↓
COMMIT / ROLLBACK
```

### What the code currently guarantees (and what it does not)

- `Runtime::cycle` runs `OBSERVE → PLAN → VALIDATE → ACT → VERIFY →
  COMMIT / ROLLBACK`. The `FORECAST` step is added by
  `forecast_runtime::ForecastRuntime` / `ForecastController`, which wrap
  `Runtime`; a plain `Runtime::cycle` plans on current observations only.
- Before planning, the runtime withholds context values that are non-finite or
  contradicted by the observation evidence (a signal that only has invalid
  observations). Each withheld value is reported as a runtime event.
- Invariant validation is delegated to the trusted `TransactionalActuator`.
  The runtime only enforces that every applicable invariant has at least one
  check and that all checks succeed. `InvariantCheck::holds` and
  `RollbackRecord::invariants_restored` are adapter attestations, not proofs.
- The reference adapters (`TransactionalRam`, `TransactionalConcurrency`)
  bind plans to their own declaration by structural fingerprint, report one
  check per declared invariant (an invariant kind they do not enforce is
  reported as failing), and re-establish validation in `prepare` instead of
  trusting the public `ValidatedPlan::validated` flag.
- A transaction whose rollback failed stays pending; the adapter refuses new
  preparations until `recover_pending()` restores or releases it. A
  preparation the runtime refuses is released through
  `TransactionalActuator::abort_prepared`.
- Declared objectives (`optimize(...)`) are carried through the EIR but no
  runtime planner weighs them yet; `FirstGroundedPlanner`, `ThresholdPlanner`
  and `HeadroomPlanner` ignore them. Objective ordering is used by the
  kernel-realization planner (`elastic-kernel`) only.
- The only physical actuators are in-process: a `Vec<u8>` RAM commitment and a
  concurrency-permit counter. Thermal/energy, batch/device and model-execution
  transactions define backend contracts that this repository implements only
  with test doubles; Linux observers are read-only. Composite atomic recovery
  (`CompositeTransactionBackend`) likewise has no production backend here.

## Provisional model

An Elastic Resource is currently modeled as:

```text
R = (K, S, D, T, I, M)
```

where:

- `K` — resource semantics / kind and capabilities,
- `S` — admissible state space,
- `D` — elastic dimensions,
- `T` — legal transitions,
- `I` — invariants that must be preserved,
- `M` — observations and cost model.

The model is intentionally provisional and will evolve as the literature review and implementation progress.

## Research documents

- [Research White Paper v0.1](docs/whitepaper/elastic-resources-whitepaper-v0.1.md)
- [Literature review](research/literature/README.md)
- [Moreau & Queinnec (2005) — Resource Aware Programming](research/literature/2005-moreau-queinnec-resource-aware-programming.md)
- [Rust Surface Model v0.1](docs/surface/rust-surface-model-v0.1.md)
- [EIR v0.1](docs/eir/eir-v0.1.md)
- [Macro guide](docs/surface/macro-guide.md)
- [Compatibility / MSRV policy](docs/release/COMPATIBILITY.md)
- [Pre-release packageability gate](docs/release/PACKAGEABILITY.md)
- [0.1.x migration contract](docs/release/MIGRATION-0.1.md)
- [Cross-repository compatibility matrix](docs/release/CROSS_REPO_COMPATIBILITY.md)

## Implementation

The first executable slices live in dependency-light crates under `crates/`:

- [`crates/elastic-core`](crates/elastic-core) — the typed Rust surface model
  (`resource`: dimensions, invariants, objectives, admissible transitions,
  capability requirements) and the representational-resource layer:
  materialized states, validated transitions
  (`PLAN → VALIDATE → COMMIT / ROLLBACK` frontier), capability sets,
  evidence tokens, and the bridge specializing declarations onto
  representation transitions.
- [`crates/elastic-eir`](crates/elastic-eir) — deterministic lowering of
  declarations into a validated, versioned intermediate representation.
- [`crates/elastic-macros`](crates/elastic-macros) —
  `#[derive(ElasticResource)]` plus the embedded `elastic!` language, both
  lowering onto the same typed resource/EIR semantics.
- [`crates/elastic`](crates/elastic) — user-facing facade with a prelude.
- [`crates/elastic-adapters`](crates/elastic-adapters) — concrete in-process
  actuation boundaries for RAM budgets and concurrency permits; adapters
  revalidate invariants immediately before applying physical changes.
- [`crates/elastic-downstream`](crates/elastic-downstream) — compile-time
  consumer guard proving that downstream users can depend only on the public
  `elastic` facade rather than internal implementation crates.
- [`crates/elastic-kv`](crates/elastic-kv) — KV-cache representation
  contracts: page descriptors, reusable attention views, epoch delta traces.
- [`crates/elastic-kernel`](crates/elastic-kernel) — generic
  kernel-realization planning: capability snapshots, candidate contracts,
  deterministic objective-ordered selection with auditable evidence, workload
  dispatch-grid validation, and the realization lifecycle
  ([design note](docs/design/kernel-realization-planning.md)).

All production crates are `#![forbid(unsafe_code)]`; the semantic core is
dependency-free and introduces no OS, filesystem, or accelerator assumptions.

## Embedded Rust language

ElasticXxx now has an embedded declaration language over the same typed core. A
single resource can be declared without a carrier struct:

```rust
use elastic::prelude::*;

elastic! {
    pub resource inference_budget {
        class(configurational);
        allow(concurrency, energy);
        preserve(identity);
        optimize(latency, energy);
        observe(utilization, thermal_margin, energy_rate);
    }
}

let spec = inference_budget::resource_spec()?;
```

Multiple independent resources can be assembled into the existing deterministic
`EirDocument` model:

```rust
elastic! {
    pub document inference_stack {
        resource workers {
            class(shared);
            allow(parallelism);
        }
        resource cache {
            class(representational);
            allow(representation, residency);
            preserve(contents);
        }
    }
}

let eir = inference_stack::document()?;
```

The language does not own a second runtime or validation model. Resource bodies
reuse the derive/builder path, and multi-resource documents reuse
`EirDocumentBuilder`. Co-membership in a document does not yet imply shared
budgets, dependency ordering, atomic actuation or composite rollback; those
semantics are separate language/runtime phases. See
[language v0.1](docs/language/ELASTIC-LANGUAGE-0.1.md),
[language v0.2](docs/language/ELASTIC-LANGUAGE-0.2.md), and the
[normative macro guide](docs/surface/macro-guide.md).

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo run -p memorithm-elastic --example manual_declaration
cargo run -p memorithm-elastic --example macro_declaration
cargo run -p memorithm-elastic --example elastic_language
cargo run -p memorithm-elastic --example elastic_document
cargo run -p memorithm-elastic --example worker_pool
cargo run -p memorithm-elastic-kv --example kv_representation_flow
```

Hardening infrastructure lives outside the production workspace in `fuzz/`.
Relevant pull requests compile its fuzz targets, while the scheduled/manual
`continuous-hardening` workflow runs bounded fuzzing and Miri over
`elastic-core` and `elastic-kv`.

## Using the facade (crates.io-oriented)

Once publication is separately authorized, consumers will depend on
`memorithm-elastic` and import `elastic`. Until then, use the workspace path:

```toml
[dependencies]
elastic = { package = "memorithm-elastic", path = "crates/elastic" }
```

Crate-facing documentation lives in [`crates/elastic/README.md`](crates/elastic/README.md).
Release packaging, naming, and compatibility contracts live under
[`docs/release/`](docs/release/).

## Boolean elasticity programme

Boolean logic is an eligibility layer around numerical resource planning, not a
replacement for measurements, forecasts or numeric objectives. The public
`elastic` facade exposes stable predicate keys, `ElasticPredicates`,
`ElasticGuard`, three-valued facts, guarded EIR, runtime preplanning, invariant
prechecks and decision traces. Missing evidence remains `Unknown`.

`BooleanGuardPlanner` supplies existing numeric planners with a validated EIR
view containing only eligible, in-scope candidates. The view preserves semantic
invariants and objective priority; the returned candidate is rechecked before
leaving planning. `EirGuardedResource::restrict_to_eligible` requires a pruning
report bound to the complete source resource and guard policy. Bare candidate
lists cannot access the internal structural projection. Neither API authorizes
physical effects, and runtime freshness checks remain mandatory.

See [the survivor-only planning contract](docs/design/boolean-survivor-planning.md)
for outcome rules, compatibility changes, facade-only regression commands,
projection costs, and the distinction between original and projected identity.
The BE0–BE15 roadmap remains the source of implementation priorities through
[the agent bootstrap](AGENTS.md).

BE0–BE15 are qualified within their explicitly bounded prepublication scopes.
The resulting 0.1.0 checkpoint is retained as an internal reproducible baseline;
registry publication and mutation are explicitly suspended while the embedded
language and multi-resource runtime continue to evolve. The BooleanLab bridge is
exact-vector/test oriented, and the TDI-9.3 bridge remains representation-only
and non-final: missing source predicates stay `Unknown` and cannot become a TDI
action or scientific authority. No Boolean speedup or completed end-to-end
production qualification is inferred from these integration slices.

## Research method

Prior mechanisms are classified as:

- **ADOPT** — retain substantially unchanged;
- **ADAPT** — retain the principle but generalize or alter the mechanism;
- **REJECT** — incompatible with the emerging Elastic model or unnecessary;
- **INVESTIGATE** — promising, but requiring formal or experimental comparison.

The goal is not to differ from prior work for its own sake. Where an existing mechanism is stronger, ElasticXxx should reuse it and cite it.

## Scope

Candidate elastic domains include memory, compute, accelerators, concurrency, batching, scheduling, storage, I/O, networking, locality, bandwidth, caches, context/KV-cache management, model placement, routing, representation, precision, parallelism, replication, recomputation, checkpointing, energy, thermal constraints, distributed resources, and agent/LLM execution.

Not everything is elastic. Correctness, memory safety, type safety, authorization, cryptographic guarantees, and explicitly declared semantic invariants constrain adaptation rather than being silently weakened by it.

## Incubation

SLHAv2 is intended to be the first demanding reference environment. The core Elastic resource model itself should remain independent of LLM-specific assumptions, CUDA, or any single hardware topology.

## Status

Shipable **0.1.x** product surface on the `elastic` facade, with ELANG language
work and BE15f prepublication engineering complete on `main`. Registry
publication is **not authorized**: every registry-visible package keeps
`publish = false`, and crates.io release remains a separate decision after a
fresh name recheck, dependency-order publish, non-leaf archive inspection, and
clean downstream install. See [PACKAGEABILITY.md](docs/release/PACKAGEABILITY.md),
[PRODUCTIZATION-V1.json](docs/release/PRODUCTIZATION-V1.json), and
[`scripts/rehearse_crates_io_publish.sh`](scripts/rehearse_crates_io_publish.sh)
for the packaging rehearsal (no `cargo publish`, no registry token).

## License

Copyright 2026 Tarek Zekriti. ElasticXxx source code is available under the [PolyForm Noncommercial License 1.0.0](LICENSE.md), with the Required Notice preserved there. Commercial use is not granted by the noncommercial license; see [LICENSING.md](LICENSING.md) for the separate commercial-licensing path. Third-party dependencies and separately identified third-party material retain their own terms and notices.
