use crate::scope::store::CSiftScopeSection;
use crate::scope::store::dims::p1::{
    CSiftDimCand, CSiftScopeDimPlan, sift_rs_f2b_dim_plan_read_fs, sift_rs_f2b_dim_plan_unpack,
    sift_rs_f2b_dim_plan_write_fs, sift_rs_f2b_dims_finalize, sift_rs_f2b_dims_from_p1,
    sift_rs_f2b_dims_hold, sift_rs_f2b_dims_layout,
};
use crate::scope::store::lineage::remap::{
    CScopeGenerationRunV3, CSiftHandoffRemap, sift_rs_f2b_lineage_plan_remap,
};
use crate::scope::store::lineage::rewrite::{
    sift_rs_f2b_handoff_build_object, sift_rs_f2b_handoff_rewrite_ent_route,
    sift_rs_f2b_handoff_rewrite_mpost,
};
use crate::scope::store::pack_open::CSiftManifestScopeRef;
use crate::scope::store::prebuilt_lineage::{
    CSiftLineageFoldBuf, CSiftLineageLog, sift_rs_f2b_commit_lineage_cas,
    sift_rs_f2b_foreach_summary, sift_rs_f2b_lineage_abort, sift_rs_f2b_lineage_attach_run,
    sift_rs_f2b_lineage_fold_add, sift_rs_f2b_lineage_has_folded, sift_rs_f2b_lineage_parse_bytes,
    sift_rs_f2b_lineage_prune, sift_rs_f2b_lineage_read, sift_rs_f2b_lineage_retired_lossless,
    sift_rs_f2b_prebuildable, sift_rs_f2b_scope_dependents, sift_rs_f2b_validate_one,
};
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use crate::scope::store::refresh::parts::{
    sift_rs_f2b_checkpoint_diff, sift_rs_f2b_checkpoint_diff_pairs, sift_rs_f2b_lazy_slot_load,
    sift_rs_f2b_refresh_parts,
};
use core::ffi::{c_char, c_void};
use core::mem::MaybeUninit;
use core::ptr;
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
pub(crate) unsafe fn sift_f2s_dim_plan_unpack(
    n: u32,
    lens: *const u32,
    data: *mut c_char,
    plan: *mut CSiftScopeDimPlan,
) {
    unsafe {
        crate::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_dim_plan_unpack(n, lens, data, plan)
        });
    }
}
pub(crate) unsafe fn sift_f2s_dim_plan_write_fs(
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
    plan: *const CSiftScopeDimPlan,
) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_dim_plan_write_fs(fs, name, plan, eb)
        });
    }
}
pub(crate) unsafe fn sift_f2s_dim_plan_read_fs(
    fs: *mut sift_abi::PgSharedFileSet,
    name: *const c_char,
    n: u32,
    dbytes: usize,
    plan: *mut CSiftScopeDimPlan,
) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_dim_plan_read_fs(fs, name, n, dbytes, plan, eb)
        });
    }
}
pub(crate) unsafe fn sift_f2s_dims_finalize(
    raw: *mut CSiftDimCand,
    nraw: u32,
    cfg: *mut c_void,
    spec: *mut c_void,
    plan: *mut CSiftScopeDimPlan,
) -> bool {
    let mut ret_val = false;
    unsafe {
        crate::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_dims_finalize(raw, nraw, cfg, spec, plan, &mut ret_val)
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_dims_from_p1(
    store: *const sift_pg_table::types::CSiftF2Store,
    codecs: *const c_void,
    cfg: *mut c_void,
    excl_leaf: i32,
    spec: *mut c_void,
    plan: *mut CSiftScopeDimPlan,
) -> bool {
    let mut ret_val = false;
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_dims_from_p1(store, codecs, cfg, excl_leaf, spec, plan, &mut ret_val, eb)
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_dims_hold(
    p: *mut c_void,
    cfg: *const c_void,
    spec: *const c_void,
) -> bool {
    let mut ret_val = false;
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_dims_hold(p, cfg.cast(), spec.cast(), &mut ret_val, eb)
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_dims_layout(
    store: *const c_void,
    meta: *const c_void,
    out: *mut c_void,
) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_dims_layout(store.cast(), meta, out.cast(), eb)
        });
    }
}
pub(crate) unsafe fn sift_f2s_handoff_rewrite_ent_route(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    old_sec: *const CSiftScopeSection,
    plan: *const c_void,
) {
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_handoff_rewrite_ent_route(out, old_sec, plan)
        });
    }
}
pub(crate) unsafe fn sift_f2s_handoff_rewrite_mpost(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    old: *const c_void,
    plan: *const c_void,
) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_handoff_rewrite_mpost(out, old, plan, eb)
        });
    }
}
pub(crate) unsafe fn sift_f2s_handoff_build_object(
    old: *const c_void,
    plan: *const c_void,
    summary: *const c_void,
    sw: *mut crate::cube::abi::SiftScopeWriteC,
    new_hdr_out: *mut c_void,
    need_rewrite_out: *mut bool,
) {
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
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_prebuildable(rel: *mut sift_abi::HostRel) -> bool {
    let mut ret_val = false;
    unsafe { crate::pg_status(rel, |eb| sift_rs_f2b_prebuildable(rel, &mut ret_val, eb)) };
    ret_val
}
pub(crate) unsafe fn sift_f2s_validate_one(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    base: *const c_void,
    mr: *const c_void,
    snap: *mut sift_abi::HostSnap,
) -> CSiftManifestScopeRef {
    let mut ret_val = MaybeUninit::<CSiftManifestScopeRef>::zeroed();
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_validate_one(heap, rel, store, base, mr, snap, ret_val.as_mut_ptr(), eb)
        });
        ret_val.assume_init()
    }
}
pub unsafe fn sift_f2s_lineage_fold_add(
    buf: *mut CSiftLineageFoldBuf,
    old_gen: u64,
    tid: u64,
    old_granule: u32,
    old_row: u16,
    flags: u16,
) {
    unsafe {
        crate::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_lineage_fold_add(buf, old_gen, tid, old_granule, old_row, flags)
        });
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_lineage_parse_bytes(
    raw: *mut u8,
    len: u64,
    log: *mut CSiftLineageLog,
) -> bool {
    let mut ret_val = false;
    unsafe {
        sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || {
            sift_rs_f2b_lineage_parse_bytes(raw, len, log, &mut ret_val)
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_lineage_read(
    rel: *mut sift_abi::HostRel,
    log: &mut CSiftLineageLog,
) -> bool {
    let mut ret_val = false;
    unsafe {
        sift_pg_base::pg::frame::pg_result(rel, || {
            sift_rs_f2b_lineage_read(rel, log, &mut ret_val)
        });
    }
    ret_val
}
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
pub unsafe extern "C" fn sift_f2s_lineage_abort(rel: *mut sift_abi::HostRel, prep: *mut c_void) {
    unsafe { crate::pg_result(rel, || sift_rs_f2b_lineage_abort(rel, prep)) };
}
pub(crate) unsafe fn sift_f2s_lineage_has_folded(
    rel: *mut sift_abi::HostRel,
    retired: *const u64,
    nretired: u32,
    deltas_only: bool,
    rows: *mut u64,
) -> bool {
    let mut ret_val = false;
    unsafe {
        crate::pg_result(rel, || {
            sift_rs_f2b_lineage_has_folded(rel, retired, nretired, deltas_only, rows, &mut ret_val)
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_lineage_retired_lossless(
    rel: *mut sift_abi::HostRel,
    diff: *const CSiftF2PartDiff,
    parts: *const crate::scope::store::structs::CScopeParts,
) -> bool {
    let mut ret_val = false;
    unsafe {
        crate::pg_result(rel, || {
            sift_rs_f2b_lineage_retired_lossless(rel, diff, parts, &mut ret_val)
        });
    }
    ret_val
}
pub unsafe fn sift_f2s_scope_dependents(rel: *mut sift_abi::HostRel) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_scope_dependents(rel, &mut ret_val, eb)
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_foreach_summary(
    rel: *mut sift_abi::HostRel,
    func: Option<unsafe extern "C" fn(*const crate::cube::abi::SiftScopeMetaC, *mut c_void)>,
    arg: *mut c_void,
) -> bool {
    let mut ret_val = false;
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_foreach_summary(rel, func, arg, &mut ret_val, eb)
        });
    }
    ret_val
}
pub unsafe extern "C" fn sift_f2s_commit_lineage_cas(
    rel: *mut sift_abi::HostRel,
    new_ref: *mut CSiftManifestScopeRef,
    old_ref: *const CSiftManifestScopeRef,
    rel_ext: *mut c_void,
    nrel: i32,
) {
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_commit_lineage_cas(rel, new_ref, old_ref, rel_ext, nrel, eb)
        });
    }
}
pub(crate) unsafe fn sift_f2s_lineage_prune(rel: *mut sift_abi::HostRel) {
    unsafe { crate::pg_result(rel, || sift_rs_f2b_lineage_prune(rel)) };
}
pub(crate) unsafe fn sift_f2s_lazy_slot_load(
    p: *mut crate::scope::store::structs::CScopeParts,
    gidx: u32,
    g: *mut u32,
) -> *mut c_void {
    let mut ret_val = ptr::null_mut();
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_lazy_slot_load(p, gidx, g, &mut ret_val, eb)
        });
    }
    ret_val
}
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
