//! Direct C-ABI entrypoints for `scope_lineage_api`.

use core::ffi::{c_char, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use crate::scope::store::CSiftScopeSection;
use crate::scope::store::dims::p1::CSiftDimCand;
use crate::scope::store::dims::p1::CSiftScopeDimPlan;
use crate::scope::store::dims::p1::sift_rs_f2b_dim_plan_read_fs;
use crate::scope::store::dims::p1::sift_rs_f2b_dim_plan_unpack;
use crate::scope::store::dims::p1::sift_rs_f2b_dim_plan_write_fs;
use crate::scope::store::dims::p1::sift_rs_f2b_dims_finalize;
use crate::scope::store::dims::p1::sift_rs_f2b_dims_from_p1;
use crate::scope::store::dims::p1::sift_rs_f2b_dims_hold;
use crate::scope::store::dims::p1::sift_rs_f2b_dims_layout;
use crate::scope::store::lineage::remap::CScopeGenerationRunV3;
use crate::scope::store::lineage::remap::CSiftHandoffRemap;
use crate::scope::store::lineage::remap::sift_rs_f2b_lineage_plan_remap;
use crate::scope::store::lineage::rewrite::sift_rs_f2b_handoff_build_object;
use crate::scope::store::lineage::rewrite::sift_rs_f2b_handoff_rewrite_ent_route;
use crate::scope::store::lineage::rewrite::sift_rs_f2b_handoff_rewrite_mpost;
use crate::scope::store::pack_open::CSiftManifestScopeRef;
use crate::scope::store::prebuilt_lineage::CSiftLineageFoldBuf;
use crate::scope::store::prebuilt_lineage::CSiftLineageLog;
use crate::scope::store::prebuilt_lineage::sift_rs_f2b_commit_lineage_cas;
use crate::scope::store::prebuilt_lineage::sift_rs_f2b_foreach_summary;
use crate::scope::store::prebuilt_lineage::sift_rs_f2b_lineage_abort;
use crate::scope::store::prebuilt_lineage::sift_rs_f2b_lineage_attach_run;
use crate::scope::store::prebuilt_lineage::sift_rs_f2b_lineage_fold_add;
use crate::scope::store::prebuilt_lineage::sift_rs_f2b_lineage_has_folded;
use crate::scope::store::prebuilt_lineage::sift_rs_f2b_lineage_parse_bytes;
use crate::scope::store::prebuilt_lineage::sift_rs_f2b_lineage_prune;
use crate::scope::store::prebuilt_lineage::sift_rs_f2b_lineage_read;
use crate::scope::store::prebuilt_lineage::sift_rs_f2b_lineage_retired_lossless;
use crate::scope::store::prebuilt_lineage::sift_rs_f2b_prebuildable;
use crate::scope::store::prebuilt_lineage::sift_rs_f2b_scope_dependents;
use crate::scope::store::prebuilt_lineage::sift_rs_f2b_validate_one;
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use crate::scope::store::refresh::parts::sift_rs_f2b_checkpoint_diff;
use crate::scope::store::refresh::parts::sift_rs_f2b_checkpoint_diff_pairs;
use crate::scope::store::refresh::parts::sift_rs_f2b_lazy_slot_load;
use crate::scope::store::refresh::parts::sift_rs_f2b_refresh_parts;

/// Direct C-ABI entrypoint `sift_f2s_lineage_plan_remap`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2s_lineage_plan_remap(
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
        crate::pg_result(ptr::null_mut(), || {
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
            )
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_dim_plan_unpack`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_dim_plan_unpack(
    n: u32,
    lens: *const u32,
    data: *mut c_char,
    plan: *mut CSiftScopeDimPlan,
) {
    // SAFETY: invokes `sift_rs_f2b_dim_plan_unpack` under `pg_rs_call`.
    unsafe {
        crate::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_dim_plan_unpack(n, lens, data, plan)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_dim_plan_write_fs`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_dim_plan_write_fs(
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
    plan: *const CSiftScopeDimPlan,
) {
    // SAFETY: invokes `sift_rs_f2b_dim_plan_write_fs` under `pg_rs_call`.
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_dim_plan_write_fs(fs, name, plan, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_dim_plan_read_fs`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_dim_plan_read_fs(
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
    n: u32,
    dbytes: usize,
    plan: *mut CSiftScopeDimPlan,
) {
    // SAFETY: invokes `sift_rs_f2b_dim_plan_read_fs` under `pg_rs_call`.
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_dim_plan_read_fs(fs, name, n, dbytes, plan, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_dims_finalize`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_dims_finalize(
    raw: *mut CSiftDimCand,
    nraw: u32,
    cfg: *mut c_void,
    spec: *mut c_void,
    plan: *mut CSiftScopeDimPlan,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_dims_finalize` under `pg_rs_call`.
    unsafe {
        crate::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_dims_finalize(raw, nraw, cfg, spec, plan, &mut ret_val)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_dims_from_p1`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_dims_from_p1(
    store: *const sift_pg_table::types::CSiftF2Store,
    codecs: *const c_void,
    cfg: *mut c_void,
    excl_leaf: i32,
    spec: *mut c_void,
    plan: *mut CSiftScopeDimPlan,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_dims_from_p1` under `pg_rs_call`.
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_dims_from_p1(store, codecs, cfg, excl_leaf, spec, plan, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_dims_hold`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_dims_hold(
    p: *mut c_void,
    cfg: *const c_void,
    spec: *const c_void,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_dims_hold` under `pg_rs_call`.
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_dims_hold(p, cfg.cast(), spec.cast(), &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_dims_layout`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_dims_layout(
    store: *const c_void,
    meta: *const c_void,
    out: *mut c_void,
) {
    // SAFETY: invokes `sift_rs_f2b_dims_layout` under `pg_rs_call`.
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_dims_layout(store.cast(), meta, out.cast(), eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_handoff_rewrite_ent_route`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_handoff_rewrite_ent_route(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    old_sec: *const CSiftScopeSection,
    plan: *const c_void,
) {
    // SAFETY: invokes `sift_rs_f2b_handoff_rewrite_ent_route` under `pg_rs_call`.
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_handoff_rewrite_ent_route(out, old_sec, plan)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_handoff_rewrite_mpost`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_handoff_rewrite_mpost(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    old: *const c_void,
    plan: *const c_void,
) {
    // SAFETY: invokes `sift_rs_f2b_handoff_rewrite_mpost` under `pg_rs_call`.
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_handoff_rewrite_mpost(out, old, plan, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_handoff_build_object`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_handoff_build_object(
    old: *const c_void,
    plan: *const c_void,
    summary: *const c_void,
    sw: *mut crate::cube::abi::SiftScopeWriteC,
    new_hdr_out: *mut c_void,
    need_rewrite_out: *mut bool,
) {
    // SAFETY: invokes `sift_rs_f2b_handoff_build_object` under `pg_rs_call`.
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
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
pub unsafe extern "C" fn sift_f2_scope_prebuildable(rel: *mut sift_abi::HostRel) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_prebuildable` under `pg_rs_call`.
    unsafe { crate::pg_status(rel, |eb| sift_rs_f2b_prebuildable(rel, &mut ret_val, eb)) };
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_validate_one`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_validate_one(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    base: *const c_void,
    mr: *const c_void,
    snap: *mut sift_abi::HostSnap,
) -> CSiftManifestScopeRef {
    let mut ret_val = MaybeUninit::<CSiftManifestScopeRef>::zeroed();
    // SAFETY: initializes `ret_val` via `sift_rs_f2b_validate_one` under `pg_rs_call`.
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_validate_one(heap, rel, store, base, mr, snap, ret_val.as_mut_ptr(), eb)
        });
        ret_val.assume_init()
    }
}

/// Direct C-ABI entrypoint `sift_f2s_lineage_fold_add`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub unsafe fn sift_f2s_lineage_fold_add(
    buf: *mut CSiftLineageFoldBuf,
    old_gen: u64,
    tid: u64,
    old_granule: u32,
    old_row: u16,
    flags: u16,
) {
    // SAFETY: invokes `sift_rs_f2b_lineage_fold_add` under `pg_rs_call`.
    unsafe {
        crate::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_lineage_fold_add(buf, old_gen, tid, old_granule, old_row, flags)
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
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_lineage_parse_bytes(raw, len, log, &mut ret_val)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_lineage_read`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_lineage_read(
    rel: *mut sift_abi::HostRel,
    log: &mut CSiftLineageLog,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_lineage_read` under `pg_rs_call`.
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || {
            sift_rs_f2b_lineage_read(rel, log, &mut ret_val)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_lineage_attach_run`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_f2s_lineage_attach_run(
    rel: *mut sift_abi::HostRel,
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
        crate::pg_status(rel, |eb| {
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

/// Direct C-ABI entrypoint `sift_f2s_lineage_abort`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub unsafe extern "C" fn sift_f2s_lineage_abort(rel: *mut sift_abi::HostRel, prep: *mut c_void) {
    // SAFETY: invokes `sift_rs_f2b_lineage_abort` under `pg_rs_call`.
    unsafe { crate::pg_result(rel, || sift_rs_f2b_lineage_abort(rel, prep)) };
}

/// Direct C-ABI entrypoint `sift_f2s_lineage_has_folded`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_lineage_has_folded(
    rel: *mut sift_abi::HostRel,
    retired: *const u64,
    nretired: u32,
    deltas_only: bool,
    rows: *mut u64,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_lineage_has_folded` under `pg_rs_call`.
    unsafe {
        crate::pg_result(rel, || {
            sift_rs_f2b_lineage_has_folded(rel, retired, nretired, deltas_only, rows, &mut ret_val)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_lineage_retired_lossless`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_lineage_retired_lossless(
    rel: *mut sift_abi::HostRel,
    diff: *const CSiftF2PartDiff,
    parts: *const crate::scope::store::structs::CScopeParts,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_lineage_retired_lossless` under `pg_rs_call`.
    unsafe {
        crate::pg_result(rel, || {
            sift_rs_f2b_lineage_retired_lossless(rel, diff, parts, &mut ret_val)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_scope_dependents`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub unsafe fn sift_f2s_scope_dependents(rel: *mut sift_abi::HostRel) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_scope_dependents` under `pg_rs_call`.
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_scope_dependents(rel, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_foreach_summary`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_foreach_summary(
    rel: *mut sift_abi::HostRel,
    func: Option<unsafe extern "C" fn(*const crate::cube::abi::SiftScopeMetaC, *mut c_void)>,
    arg: *mut c_void,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_foreach_summary` under `pg_rs_call`.
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_foreach_summary(rel, func, arg, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_commit_lineage_cas`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub unsafe extern "C" fn sift_f2s_commit_lineage_cas(
    rel: *mut sift_abi::HostRel,
    new_ref: *mut CSiftManifestScopeRef,
    old_ref: *const CSiftManifestScopeRef,
    rel_ext: *mut c_void,
    nrel: i32,
) {
    // SAFETY: invokes `sift_rs_f2b_commit_lineage_cas` under `pg_rs_call`.
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_commit_lineage_cas(rel, new_ref, old_ref, rel_ext, nrel, eb)
        });
    }
}

/// Direct C-ABI entrypoint `sift_f2s_lineage_prune`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_lineage_prune(rel: *mut sift_abi::HostRel) {
    // SAFETY: invokes `sift_rs_f2b_lineage_prune` under `pg_rs_call`.
    unsafe { crate::pg_result(rel, || sift_rs_f2b_lineage_prune(rel)) };
}

/// Direct C-ABI entrypoint `sift_f2s_lazy_slot_load`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
pub(crate) unsafe fn sift_f2s_lazy_slot_load(
    p: *mut crate::scope::store::structs::CScopeParts,
    gidx: u32,
    g: *mut u32,
) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_lazy_slot_load` under `pg_rs_call`.
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_lazy_slot_load(p, gidx, g, &mut ret_val, eb)
        });
    }
    ret_val
}

/// Direct C-ABI entrypoint `sift_f2s_checkpoint_diff`.
///
/// # Safety
/// All pointer arguments must satisfy the C signature contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2s_checkpoint_diff(
    heap: *mut sift_abi::HostRel,
    owner: *mut c_void,
    cfg: *const c_void,
    snap: *mut sift_abi::HostSnap,
    old: *const c_void,
    write: bool,
    limit: u32,
    out: *mut c_void,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_checkpoint_diff` under `pg_rs_call`.
    unsafe {
        crate::pg_status(owner.cast(), |eb| {
            sift_rs_f2b_checkpoint_diff(
                heap.cast(),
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2s_checkpoint_diff_pairs(
    storage: *const c_void,
    heap: *mut sift_abi::HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    cfg: *mut c_void,
    snap: *mut sift_abi::HostSnap,
    old: *const c_void,
    rb: *const c_void,
    live_rows: u64,
    rebuild_steps: u64,
    changed: *mut c_void,
    edits_out: *mut *mut c_void,
    ranged: &mut bool,
    fallback_reason_out: &mut *const core::ffi::c_char,
) -> bool {
    let mut ret_val = false;
    // SAFETY: invokes `sift_rs_f2b_checkpoint_diff_pairs` under `pg_rs_call`.
    unsafe {
        let rel = crate::scope::store::storage_summaries(storage.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_checkpoint_diff_pairs(
                storage.cast(),
                heap.cast(),
                store,
                cfg,
                snap,
                old,
                rb.cast(),
                live_rows,
                rebuild_steps,
                changed.cast(),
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
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2s_refresh_parts(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    cfg: *const c_void,
    snap: *mut sift_abi::HostSnap,
    pm: *mut c_void,
    mr: *const c_void,
    old: *const crate::cube::abi::SiftScopeMetaC,
    diff: *const CSiftF2PartDiff,
) -> *mut crate::scope::store::structs::CScopeParts {
    let mut ret_val = ptr::null_mut();
    // SAFETY: invokes `sift_rs_f2b_refresh_parts` under `pg_rs_call`.
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_refresh_parts(
                heap.cast(),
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
