//! Direct C-ABI entrypoints for `scope_lineage_api`.

use core::ffi::{c_char, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use crate::r3_f2_pc_ffi::pg_rs_call;

use super::CSiftScopeSection;
use super::dims_p1_ffi::{
    CSiftDimCand, CSiftScopeDimPlan, sift_rs_f2b_dim_plan_read_fs, sift_rs_f2b_dim_plan_unpack,
    sift_rs_f2b_dim_plan_write_fs, sift_rs_f2b_dims_finalize, sift_rs_f2b_dims_from_p1,
    sift_rs_f2b_dims_hold, sift_rs_f2b_dims_layout,
};
use super::lineage_remap_ffi::{
    CScopeGenerationRunV3, CSiftHandoffRemap, sift_rs_f2b_lineage_plan_remap,
};
use super::lineage_rewrite_ffi::{
    sift_rs_f2b_handoff_build_object, sift_rs_f2b_handoff_rewrite_ent_route,
    sift_rs_f2b_handoff_rewrite_mpost,
};
use super::pack_open::CSiftManifestScopeRef;
use super::prebuilt_lineage_ffi::{
    CSiftLineageFoldBuf, CSiftLineageLog, sift_rs_f2b_commit_lineage_cas,
    sift_rs_f2b_foreach_summary, sift_rs_f2b_lineage_abort, sift_rs_f2b_lineage_attach_run,
    sift_rs_f2b_lineage_fold_add, sift_rs_f2b_lineage_has_folded, sift_rs_f2b_lineage_parse_bytes,
    sift_rs_f2b_lineage_prune, sift_rs_f2b_lineage_read, sift_rs_f2b_lineage_retired_lossless,
    sift_rs_f2b_prebuildable, sift_rs_f2b_scope_dependents, sift_rs_f2b_validate_one,
};
use super::refresh_budget::CSiftF2PartDiff;
use super::refresh_parts_ffi::{
    sift_rs_f2b_checkpoint_diff, sift_rs_f2b_checkpoint_diff_pairs, sift_rs_f2b_lazy_slot_load,
    sift_rs_f2b_refresh_parts, sift_rs_f2b_v3_attach_lazy, sift_rs_f2b_v3_plan_diff,
    sift_rs_f2b_v3_runs_build,
};

/// Direct C-ABI entrypoint `sift_f2s_lineage_plan_remap`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2s_lineage_plan_remap(
    old: *const c_void,
    diff: *const CSiftF2PartDiff,
    log: *const c_void,
    aff: *mut c_void,
    naff: u32,
    _naff_runs: u32,
    runs: *mut CScopeGenerationRunV3,
    part_to_aff: *const c_void,
    retired_set: *const c_void,
    added_set: *const c_void,
    read_bloom: u64,
    out: *mut CSiftHandoffRemap,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_lineage_plan_remap` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_lineage_plan_remap(
                old,
                diff,
                log,
                aff,
                naff,
                _naff_runs,
                runs,
                part_to_aff,
                retired_set,
                added_set,
                read_bloom,
                out,
                &mut ret_val,
                eb,
            )
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_dim_plan_unpack`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_dim_plan_unpack(
    n: u32,
    lens: *const u32,
    data: *mut c_char,
    plan: *mut CSiftScopeDimPlan,
) {
    // SAFETY: invokes `sift_rs_f2b_dim_plan_unpack` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_dim_plan_unpack(n, lens, data, plan, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_dim_plan_write_fs`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_dim_plan_write_fs(
    fs: *mut c_void,
    name: *const c_char,
    plan: *const CSiftScopeDimPlan,
) {
    // SAFETY: invokes `sift_rs_f2b_dim_plan_write_fs` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_dim_plan_write_fs(fs, name, plan, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_dim_plan_read_fs`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_dim_plan_read_fs(
    fs: *mut c_void,
    name: *const c_char,
    n: u32,
    dbytes: usize,
    plan: *mut CSiftScopeDimPlan,
) {
    // SAFETY: invokes `sift_rs_f2b_dim_plan_read_fs` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_dim_plan_read_fs(fs, name, n, dbytes, plan, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_dims_finalize`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_dims_finalize(
    raw: *mut CSiftDimCand,
    nraw: u32,
    cfg: *mut c_void,
    spec: *mut c_void,
    plan: *mut CSiftScopeDimPlan,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_dims_finalize` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_dims_finalize(raw, nraw, cfg, spec, plan, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_dims_from_p1`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_dims_from_p1(
    store: *const c_void,
    codecs: *const c_void,
    cfg: *mut c_void,
    excl_leaf: i32,
    spec: *mut c_void,
    plan: *mut CSiftScopeDimPlan,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_dims_from_p1` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_dims_from_p1(store, codecs, cfg, excl_leaf, spec, plan, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_dims_hold`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_dims_hold(
    p: *mut c_void,
    cfg: *const c_void,
    spec: *const c_void,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_dims_hold` under `pg_rs_call`.
    unsafe {
        let rel = super::parts_rel(p);
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_dims_hold(p, cfg, spec, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_dims_layout`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_dims_layout(
    store: *const c_void,
    meta: *const c_void,
    out: *mut c_void,
) {
    // SAFETY: invokes `sift_rs_f2b_dims_layout` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_dims_layout(store, meta, out, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_handoff_rewrite_ent_route`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_handoff_rewrite_ent_route(
    out: *mut c_void,
    old_sec: *const CSiftScopeSection,
    plan: *const c_void,
) {
    // SAFETY: invokes `sift_rs_f2b_handoff_rewrite_ent_route` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_handoff_rewrite_ent_route(out, old_sec, plan, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_handoff_rewrite_mpost`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_handoff_rewrite_mpost(
    out: *mut c_void,
    old: *const c_void,
    plan: *const c_void,
) {
    // SAFETY: invokes `sift_rs_f2b_handoff_rewrite_mpost` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_handoff_rewrite_mpost(out, old, plan, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_handoff_build_object`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_handoff_build_object(
    old: *const c_void,
    plan: *const c_void,
    summary: *const c_void,
    sw: *mut c_void,
    new_hdr_out: *mut c_void,
    need_rewrite_out: *mut bool,
) {
    // SAFETY: invokes `sift_rs_f2b_handoff_build_object` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_handoff_build_object(
                old,
                plan,
                summary,
                sw,
                new_hdr_out,
                need_rewrite_out,
                eb,
            )
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2_scope_prebuildable`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_prebuildable(rel: *mut c_void) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_prebuildable` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| sift_rs_f2b_prebuildable(rel, &mut ret_val, eb));
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_validate_one`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_validate_one(
    heap: *mut c_void,
    rel: *mut c_void,
    store: *mut c_void,
    base: *const c_void,
    mr: *const c_void,
    snap: *mut c_void,
) -> CSiftManifestScopeRef {
    let mut ret_val = MaybeUninit::<CSiftManifestScopeRef>::zeroed();
    // SAFETY: initializes `ret_val` via `sift_rs_f2b_validate_one` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_validate_one(heap, rel, store, base, mr, snap, ret_val.as_mut_ptr(), eb)
        });
        ret_val.assume_init()
    }
}

/// Direct C-ABI entrypoint `sift_f2s_lineage_fold_add`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_lineage_fold_add(
    buf: *mut CSiftLineageFoldBuf,
    old_gen: u64,
    tid: u64,
    old_granule: u32,
    old_row: u16,
    flags: u16,
) {
    // SAFETY: invokes `sift_rs_f2b_lineage_fold_add` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_lineage_fold_add(buf, old_gen, tid, old_granule, old_row, flags, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_lineage_parse_bytes`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_lineage_parse_bytes(
    raw: *mut u8,
    len: u64,
    log: *mut CSiftLineageLog,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_lineage_parse_bytes` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_lineage_parse_bytes(raw, len, log, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_lineage_read`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_lineage_read(
    rel: *mut c_void,
    log: *mut CSiftLineageLog,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_lineage_read` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_lineage_read(rel, log, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_lineage_attach_run`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2s_lineage_attach_run(
    rel: *mut c_void,
    part_id: u64,
    draft: *mut c_void,
    inputs: *const u8,
    stride: usize,
    nold: i32,
    outputs: *const c_void,
    nnew: i32,
    pure_granule_order: bool,
    dead_dropped: u64,
    aborted_dropped: u64,
    folded_deltas: bool,
    fold_buf: *const CSiftLineageFoldBuf,
    prep: *mut c_void,
    edit: *mut c_void,
    rel_ext: *mut *mut c_void,
    nrel: *mut i32,
) {
    // SAFETY: invokes `sift_rs_f2b_lineage_attach_run` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_lineage_attach_run(
                rel,
                part_id,
                draft,
                inputs,
                stride,
                nold,
                outputs,
                nnew,
                pure_granule_order,
                dead_dropped,
                aborted_dropped,
                folded_deltas,
                fold_buf,
                prep,
                edit,
                rel_ext,
                nrel,
                eb,
            )
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_lineage_attach`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2s_lineage_attach(
    rel: *mut c_void,
    part_id: u64,
    inputs: *const u8,
    stride: usize,
    nold: i32,
    outputs: *const c_void,
    nnew: i32,
    pure_granule_order: bool,
    dead_dropped: u64,
    aborted_dropped: u64,
    folded_deltas: bool,
    fold_buf: *const CSiftLineageFoldBuf,
    prep: *mut c_void,
    edit: *mut c_void,
    rel_ext: *mut *mut c_void,
    nrel: *mut i32,
) {
    // SAFETY: invokes `sift_rs_f2b_lineage_attach_run` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_lineage_attach_run(
                rel,
                part_id,
                ptr::null_mut(),
                inputs,
                stride,
                nold,
                outputs,
                nnew,
                pure_granule_order,
                dead_dropped,
                aborted_dropped,
                folded_deltas,
                fold_buf,
                prep,
                edit,
                rel_ext,
                nrel,
                eb,
            )
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_lineage_abort`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_lineage_abort(rel: *mut c_void, prep: *mut c_void) {
    // SAFETY: invokes `sift_rs_f2b_lineage_abort` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| sift_rs_f2b_lineage_abort(rel, prep, eb));
    }
}

/// Direct C-ABI entrypoint `sift_f2s_lineage_has_folded`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_lineage_has_folded(
    rel: *mut c_void,
    retired: *const u64,
    nretired: u32,
    deltas_only: bool,
    rows: *mut u64,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_lineage_has_folded` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_lineage_has_folded(
                rel,
                retired,
                nretired,
                deltas_only,
                rows,
                &mut ret_val,
                eb,
            )
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_lineage_retired_lossless`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_lineage_retired_lossless(
    rel: *mut c_void,
    diff: *const CSiftF2PartDiff,
    parts: *const c_void,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_lineage_retired_lossless` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_lineage_retired_lossless(rel, diff, parts, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_scope_dependents`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_scope_dependents(rel: *mut c_void) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_scope_dependents` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_scope_dependents(rel, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_foreach_summary`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_foreach_summary(
    rel: *mut c_void,
    func: Option<unsafe extern "C" fn(*const c_void, *mut c_void)>,
    arg: *mut c_void,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_foreach_summary` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_foreach_summary(rel, func, arg, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_commit_lineage_cas`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_commit_lineage_cas(
    rel: *mut c_void,
    new_ref: *mut CSiftManifestScopeRef,
    old_ref: *const CSiftManifestScopeRef,
    rel_ext: *mut c_void,
    nrel: i32,
) {
    // SAFETY: invokes `sift_rs_f2b_commit_lineage_cas` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_commit_lineage_cas(rel, new_ref, old_ref, rel_ext, nrel, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_lineage_prune`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_lineage_prune(rel: *mut c_void) {
    // SAFETY: invokes `sift_rs_f2b_lineage_prune` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| sift_rs_f2b_lineage_prune(rel, eb));
    }
}

/// Direct C-ABI entrypoint `sift_f2s_v3_plan_diff`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_v3_plan_diff(
    old: *const c_void,
    mr: *const c_void,
    allow_skip: bool,
    plan: *mut c_void,
    d: *mut CSiftF2PartDiff,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_v3_plan_diff` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_v3_plan_diff(old, mr, allow_skip, plan, d, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_v3_runs_build`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2s_v3_runs_build(
    old: *const c_void,
    mr: *const c_void,
    force_pids: *const u64,
    nforce_pids: u32,
    allow_lazy: bool,
    idx: *mut c_void,
    mr_dirty_out: *mut *mut bool,
    lazy_rows_out: *mut u64,
    loaded_parts_out: *mut u32,
    lazy_parts_out: *mut u32,
) {
    // SAFETY: invokes `sift_rs_f2b_v3_runs_build` under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_v3_runs_build(
                old,
                mr,
                force_pids,
                nforce_pids,
                allow_lazy,
                idx,
                mr_dirty_out,
                lazy_rows_out,
                loaded_parts_out,
                lazy_parts_out,
                eb,
            )
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_lazy_slot_load`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_lazy_slot_load(
    p: *mut c_void,
    gidx: u32,
    g: *mut u32,
) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_lazy_slot_load` under `pg_rs_call`.
    unsafe {
        let rel = super::parts_rel(p);
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_lazy_slot_load(p, gidx, g, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_v3_attach_lazy`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_v3_attach_lazy(
    p: *mut c_void,
    old: *const c_void,
    mr: *const c_void,
    mr_dirty: *mut bool,
    lazy_rows: u64,
    slot_cap: i32,
) {
    // SAFETY: invokes `sift_rs_f2b_v3_attach_lazy` under `pg_rs_call`.
    unsafe {
        let rel = super::parts_rel(p);
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_v3_attach_lazy(p, old, mr, mr_dirty, lazy_rows, slot_cap, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_checkpoint_diff`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2s_checkpoint_diff(
    heap: *mut c_void,
    owner: *mut c_void,
    cfg: *const c_void,
    snap: *mut c_void,
    old: *const c_void,
    write: bool,
    limit: u32,
    out: *mut c_void,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_checkpoint_diff` under `pg_rs_call`.
    unsafe {
        pg_rs_call(owner, |eb| {
            sift_rs_f2b_checkpoint_diff(
                heap,
                owner,
                cfg,
                snap,
                old,
                write,
                limit,
                out,
                &mut ret_val,
                eb,
            )
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_checkpoint_diff_pairs`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2s_checkpoint_diff_pairs(
    storage: *const c_void,
    heap: *mut c_void,
    store: *mut c_void,
    cfg: *mut c_void,
    snap: *mut c_void,
    old: *const c_void,
    rb: *const c_void,
    live_rows: u64,
    rebuild_steps: u64,
    changed: *mut c_void,
    edits_out: *mut *mut c_void,
    ranged: *mut bool,
    fallback_reason_out: *mut *const core::ffi::c_char,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_checkpoint_diff_pairs` under `pg_rs_call`.
    unsafe {
        let rel = super::storage_summaries(storage.cast());
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_checkpoint_diff_pairs(
                storage,
                heap,
                store,
                cfg,
                snap,
                old,
                rb,
                live_rows,
                rebuild_steps,
                changed,
                edits_out,
                ranged,
                fallback_reason_out,
                &mut ret_val,
                eb,
            )
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_refresh_parts`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2s_refresh_parts(
    heap: *mut c_void,
    rel: *mut c_void,
    store: *mut c_void,
    cfg: *const c_void,
    snap: *mut c_void,
    pm: *mut c_void,
    mr: *const c_void,
    old: *const c_void,
    diff: *const CSiftF2PartDiff,
) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_refresh_parts` under `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_refresh_parts(
                heap,
                rel,
                store,
                cfg,
                snap,
                pm,
                mr,
                old,
                diff,
                &mut ret_val,
                eb,
            )
        });
    }
    ret_val
}
