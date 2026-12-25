//! Behavioral regression tests for Commit `6ebc12bf54`:
//! Parallelizing `state = building` async derived rebuilds (`aux_workers` budget,
//! `par_min = max_workers + 1` admission, `REINDEX CONCURRENTLY` building transition,
//! Scope parallel bypass, and `max_parallel_maintenance_workers = 0` serial fallback).

mod common;

use sift_f2_derived::{
    DerivedLedger, DirtyPlanOptions, ParallelWorkerEnv, PartDesc, RefreshBudget,
    SIFT_BASE_COMPRESSED, SIFT_BASE_REBUILT, SIFT_REFRESH_BUILDING_FAST,
    SIFT_REFRESH_BUILDING_SCOPE, SourcePart, build_dirty_plan, derived_building_flag,
    derived_refresh_max_workers, effective_parallel_workers, execute_refresh_step, inspect_ledger,
    is_derived_building, parallel_build_admit_count, parallel_refresh_min_parts,
    scope_should_apply_step_cap, scope_should_incremental_refresh,
};
use sift_f2_wire::caps::{SiftDerivedLinkMode, SiftDerivedState};
use sift_f2_wire::epoch_wire::SiftDerivedResumeCursor;
use sift_f2_wire::tags::{SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_DV_SETTLED};

use common::{make_record, must};

fn make_source(part_id: u32, part_gen: u64, nrows: u64, nbytes: u64, ngranules: u32) -> SourcePart {
    let mut part =
        PartDesc::new_derived_payload(part_gen, 200 + part_gen as u32, nrows, nbytes, ngranules);
    part.flags = (SIFT_PART_FLAG_ALL_VISIBLE | SIFT_PART_FLAG_DV_SETTLED) as u16;
    SourcePart {
        part,
        part_id,
        patched: false,
        col_delta_bloom: 0,
        has_lineage: false,
        lookup_dirty_granules: Vec::new(),
        lookup_kinds: 0,
    }
}

#[test]
fn derived_refresh_max_workers_guards_and_serial_fallback() {
    let base = ParallelWorkerEnv::default();
    assert_eq!(derived_refresh_max_workers(&base), 2);
    assert_eq!(effective_parallel_workers(&base, 7, 16, true), 2);
    assert_eq!(effective_parallel_workers(&base, 2, 16, true), 1);
    assert_eq!(effective_parallel_workers(&base, 1, 16, true), 2);
    assert_eq!(effective_parallel_workers(&base, 1, 16, false), 0);

    // Table-driven guard checks matching `sift_derived_refresh_max_workers` in `par.c`.
    let blocked_envs = [
        ParallelWorkerEnv {
            is_autovacuum: true,
            ..base
        },
        ParallelWorkerEnv {
            is_under_postmaster: false,
            ..base
        },
        ParallelWorkerEnv {
            recovery_in_progress: true,
            ..base
        },
        ParallelWorkerEnv {
            in_parallel_mode: true,
            ..base
        },
        ParallelWorkerEnv {
            is_parallel_worker: true,
            ..base
        },
        ParallelWorkerEnv {
            is_subtransaction: true,
            ..base
        },
        ParallelWorkerEnv {
            heap_is_local: true,
            ..base
        },
        ParallelWorkerEnv {
            index_is_local: true,
            ..base
        },
        ParallelWorkerEnv {
            max_parallel_workers: 0,
            ..base
        },
        ParallelWorkerEnv {
            max_parallel_maintenance_workers: 0,
            ..base
        },
        ParallelWorkerEnv {
            worker_paced: true,
            maint_async_enabled: false,
            ..base
        },
    ];
    for env in blocked_envs {
        assert_eq!(derived_refresh_max_workers(&env), 0);
        assert_eq!(effective_parallel_workers(&env, 7, 16, true), 0);
    }

    // Paced worker with async maintenance enabled is allowed; rel_parallel_workers clamps cap.
    let paced_async = ParallelWorkerEnv {
        worker_paced: true,
        maint_async_enabled: true,
        max_parallel_workers: 6,
        max_parallel_maintenance_workers: 4,
        rel_parallel_workers: Some(3),
        ..base
    };
    assert_eq!(derived_refresh_max_workers(&paced_async), 3);
    assert_eq!(
        derived_refresh_max_workers(&ParallelWorkerEnv {
            rel_parallel_workers: Some(0),
            ..paced_async
        }),
        0
    );
}

#[test]
fn building_derived_rebuild_parallel_aux_workers_vs_serial_fallback() {
    // Base REINDEX CONCURRENTLY sets SIFT_BASE_COMPRESSED | SIFT_BASE_REBUILT and changes base relfilenode
    // (`same_base == false`), immediately putting a previously Ready index into `building = true`.
    assert_ne!(SIFT_BASE_COMPRESSED & SIFT_BASE_REBUILT, SIFT_BASE_REBUILT);
    assert!(is_derived_building(false, SiftDerivedState::Ready));
    assert!(is_derived_building(true, SiftDerivedState::Building));
    assert!(!is_derived_building(true, SiftDerivedState::Ready));
    assert_eq!(derived_building_flag(false), SIFT_REFRESH_BUILDING_FAST);
    assert_eq!(derived_building_flag(true), SIFT_REFRESH_BUILDING_SCOPE);

    // 7 base parts (matching `derived_building_priority_par.sh`: >= 6 parts).
    let sources: Vec<SourcePart> = (1..=7u64)
        .map(|g| make_source(g as u32, g * 10, 2048, 20_000, 32))
        .collect();

    // Tight byte cap (15_000 < 1 part's 25_000 admit cost):
    // - In `building = true` with `max_parallel_maintenance_workers = 2`:
    //   `par_min = 3` (leader + 2 aux_workers), so BOTH `parallel_build_admit_count`
    //   and `build_dirty_plan` admit at least 3 parts per step!
    let par_env = ParallelWorkerEnv {
        max_parallel_maintenance_workers: 2,
        max_parallel_workers: 6,
        ..ParallelWorkerEnv::default()
    };
    let par_w = derived_refresh_max_workers(&par_env);
    assert_eq!(par_w, 2);
    assert_eq!(parallel_refresh_min_parts(true, par_w), 3);
    assert_eq!(parallel_refresh_min_parts(false, par_w), 1);
    assert_eq!(
        parallel_build_admit_count(&sources, 15_000, false, par_w),
        3
    );
    assert_eq!(parallel_build_admit_count(&sources, 15_000, false, 0), 1);
    assert_eq!(parallel_build_admit_count(&sources, 15_000, true, par_w), 7);

    // Scope build dispatch predicates (`src/col/f2/scope/am.c`):
    assert!(!scope_should_incremental_refresh(true, true, par_w));
    assert!(scope_should_incremental_refresh(true, true, 0));
    assert!(scope_should_incremental_refresh(true, false, par_w));
    assert!(!scope_should_apply_step_cap(15_000, false, par_w, false));
    assert!(scope_should_apply_step_cap(15_000, false, 0, false));
    assert!(scope_should_apply_step_cap(15_000, false, par_w, true));

    // Case 1: Parallel building rebuild (aux_workers = 2) drains 7 parts in 3 steps (3 + 3 + 1),
    // engaging 2 parallel aux_workers on steps 1 & 2, marking state=Building while more_work,
    // requesting `note_derived_building`, and finishing Ready with 0 inspect issues!
    let template = DerivedLedger::new(
        500,
        1663,
        0xAAAA,
        0xBBBB,
        SiftDerivedState::Building,
        SiftDerivedLinkMode::Part1To1,
    );
    let mut prev_ledger: Option<DerivedLedger> = None;
    let mut cursor = SiftDerivedResumeCursor::default();
    let mut par_step_counts = Vec::new();
    let mut par_step_workers = Vec::new();
    let mut par_notes = Vec::new();

    loop {
        let plan = build_dirty_plan(
            prev_ledger.as_ref(),
            &sources,
            DirtyPlanOptions {
                allow_reuse: true,
                att_bloom: 0,
                cursor,
                scan_cap: 15_000,
                building: true,
                aux_workers: par_w,
            },
        );
        let mut budget = RefreshBudget {
            scan_cap: 15_000,
            ..RefreshBudget::default()
        };
        let out = must(
            execute_refresh_step(
                prev_ledger.as_ref(),
                &template,
                &plan,
                42,
                &mut budget,
                |pp, _| {
                    Ok(make_record(
                        pp.source.part.part_gen,
                        2000 + pp.source.part.part_gen,
                        pp.source.part.header_blk,
                        pp.source.part.nrows,
                    ))
                },
            ),
            "parallel building step",
        );
        par_step_counts.push(out.rebuilt_parts);
        par_step_workers.push(out.aux_workers);
        par_notes.push(out.needs_building_note);

        if out.more_work {
            assert_eq!(
                out.next_ledger.header.derived_state,
                SiftDerivedState::Building as u8
            );
            assert_eq!(out.next_ledger.header.synced_base_manifest_version, 0);
            cursor = out.next_cursor;
            prev_ledger = Some(out.next_ledger);
        } else {
            assert_eq!(
                out.next_ledger.header.derived_state,
                SiftDerivedState::Ready as u8
            );
            assert_eq!(out.next_ledger.header.synced_base_manifest_version, 42);
            prev_ledger = Some(out.next_ledger);
            break;
        }
    }
    assert_eq!(par_step_counts, vec![3, 3, 1]);
    assert_eq!(par_step_workers, vec![2, 2, 0]);
    assert_eq!(par_notes, vec![true, true, false]);
    let par_final = must(
        prev_ledger.as_ref().ok_or("missing parallel final ledger"),
        "parallel final ledger",
    );
    assert!(inspect_ledger(par_final).issues.is_empty());
    assert_eq!(par_final.records.len(), 7);

    // Case 2: Serial fallback (`max_parallel_maintenance_workers = 0`) rebuilds 1 part/step
    // with 0 parallel aux_workers and reaches identical final records & epoch digest!
    let ser_env = ParallelWorkerEnv {
        max_parallel_maintenance_workers: 0,
        ..par_env
    };
    let ser_w = derived_refresh_max_workers(&ser_env);
    assert_eq!(ser_w, 0);

    let mut ser_ledger: Option<DerivedLedger> = None;
    let mut ser_cursor = SiftDerivedResumeCursor::default();
    let mut ser_steps = 0usize;
    loop {
        let plan = build_dirty_plan(
            ser_ledger.as_ref(),
            &sources,
            DirtyPlanOptions {
                allow_reuse: true,
                att_bloom: 0,
                cursor: ser_cursor,
                scan_cap: 15_000,
                building: true,
                aux_workers: ser_w,
            },
        );
        let mut budget = RefreshBudget {
            scan_cap: 15_000,
            ..RefreshBudget::default()
        };
        let out = must(
            execute_refresh_step(
                ser_ledger.as_ref(),
                &template,
                &plan,
                42,
                &mut budget,
                |pp, _| {
                    Ok(make_record(
                        pp.source.part.part_gen,
                        2000 + pp.source.part.part_gen,
                        pp.source.part.header_blk,
                        pp.source.part.nrows,
                    ))
                },
            ),
            "serial building step",
        );
        assert_eq!(out.rebuilt_parts, 1);
        assert_eq!(out.aux_workers, 0);
        ser_steps += 1;
        if out.more_work {
            ser_cursor = out.next_cursor;
            ser_ledger = Some(out.next_ledger);
        } else {
            ser_ledger = Some(out.next_ledger);
            break;
        }
    }
    assert_eq!(ser_steps, 7);
    let ser_final = must(
        ser_ledger.as_ref().ok_or("missing serial final ledger"),
        "serial final ledger",
    );
    assert!(inspect_ledger(ser_final).issues.is_empty());
    assert_eq!(ser_final.records, par_final.records);
    assert_eq!(ser_final.epoch_digest, par_final.epoch_digest);
}
