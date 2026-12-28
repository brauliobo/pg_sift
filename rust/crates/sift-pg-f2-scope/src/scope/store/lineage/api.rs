use crate::scope::store::CSiftScopeSection;
use crate::scope::store::dims::p1::{
    CSiftDimCand, CSiftScopeDimPlan, sift_rs_f2b_dim_plan_read_fs, sift_rs_f2b_dim_plan_unpack,
    sift_rs_f2b_dim_plan_write_fs, sift_rs_f2b_dims_finalize, sift_rs_f2b_dims_from_p1,
    sift_rs_f2b_dims_hold, sift_rs_f2b_dims_layout,
};
use crate::scope::store::lineage::remap::{
    CScopeGenerationRunV3, CSiftHandoffRemap, SiftRsF2bLineagePlanRemapArgs,
    sift_rs_f2b_lineage_plan_remap,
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
use core::ptr;
use sift_pg_base::pg::frame::global as pg_global;
pub(crate) struct SiftF2sLineagePlanRemapArgs {
    pub(crate) old: *const c_void,
    pub(crate) diff: *const CSiftF2PartDiff,
    pub(crate) log: *const c_void,
    pub(crate) aff: *mut c_void,
    pub(crate) naff: u32,
    pub(crate) _naff_runs: u32,
    pub(crate) runs: *mut CScopeGenerationRunV3,
    pub(crate) part_to_aff: *const c_void,
    pub(crate) retired_set: *const c_void,
    pub(crate) added_set: *const c_void,
    pub(crate) read_bloom: u64,
    pub(crate) out: *mut CSiftHandoffRemap,
}
pub(crate) unsafe fn sift_f2s_lineage_plan_remap(
    SiftF2sLineagePlanRemapArgs {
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
    }: SiftF2sLineagePlanRemapArgs,
) -> bool {
    let mut ret_val = false;
    unsafe {
        pg_global::result(|| {
            sift_rs_f2b_lineage_plan_remap(SiftRsF2bLineagePlanRemapArgs {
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
                ok_out: &mut ret_val,
            })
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
        pg_global::result(|| sift_rs_f2b_dim_plan_unpack(n, lens, data, plan));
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
    spec: *mut sift_abi::handles::SiftAggSpec,
    plan: *mut CSiftScopeDimPlan,
) -> bool {
    let mut ret_val = false;
    unsafe {
        pg_global::result(|| sift_rs_f2b_dims_finalize(raw, nraw, cfg, spec, plan, &mut ret_val));
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_dims_from_p1(
    store: *const sift_pg_table::types::CSiftF2Store,
    codecs: *const c_void,
    cfg: *mut c_void,
    excl_leaf: i32,
    spec: *mut sift_abi::handles::SiftAggSpec,
    plan: *mut CSiftScopeDimPlan,
) -> bool {
    let mut ret_val = false;
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_dims_from_p1(
                crate::scope::store::dims::lin_rt::SiftF2bHookDimsFromP1RunArgs {
                    st_ptr: store,
                    cd_ptr: codecs.cast(),
                    cfg_ptr: cfg.cast(),
                    excl_leaf,
                    spec_ptr: spec.cast(),
                    plan,
                    ok_out: &mut ret_val,
                    err: eb,
                },
            )
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_dims_hold(
    p: *mut c_void,
    cfg: *const c_void,
    spec: *const sift_abi::handles::SiftAggSpec,
) -> bool {
    let mut ret_val = false;
    unsafe {
        let rel = crate::scope::store::parts_rel(p.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_dims_hold(p.cast(), cfg.cast(), spec.cast(), &mut ret_val, eb)
        });
    }
    ret_val
}
pub(crate) unsafe fn sift_f2s_dims_layout(
    store: *const sift_abi::handles::SiftF2Store,
    meta: *const c_void,
    out: *mut c_void,
) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_dims_layout(store.cast(), meta.cast(), out.cast(), eb)
        });
    }
}
pub(crate) unsafe fn sift_f2s_handoff_rewrite_ent_route(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    old_sec: *const CSiftScopeSection,
    plan: *const sift_abi::handles::Plan,
) {
    unsafe {
        pg_global::result(|| sift_rs_f2b_handoff_rewrite_ent_route(out, old_sec, plan));
    }
}
pub(crate) unsafe fn sift_f2s_handoff_rewrite_mpost(
    out: *mut crate::cube::abi::SiftScopeWriteC,
    old: *const c_void,
    plan: *const sift_abi::handles::Plan,
) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_handoff_rewrite_mpost(out, old.cast(), plan.cast(), eb)
        });
    }
}
pub(crate) unsafe fn sift_f2s_handoff_build_object(
    old: *const c_void,
    plan: *const sift_abi::handles::Plan,
    summary: *const c_void,
    sw: *mut crate::cube::abi::SiftScopeWriteC,
    new_hdr_out: *mut c_void,
    need_rewrite_out: *mut bool,
) {
    unsafe {
        crate::pg_status(ptr::null_mut(), |eb| {
            sift_rs_f2b_handoff_build_object(
                old.cast(),
                plan.cast(),
                summary.cast(),
                sw,
                new_hdr_out.cast(),
                need_rewrite_out,
                eb,
            )
        });
    }
}
pub unsafe extern "C" fn sift_f2_scope_prebuildable(rel: *mut sift_abi::HostRel) -> bool {
    let mut ret_val = false;
    unsafe { crate::pg_status(rel, |eb| sift_rs_f2b_prebuildable(rel, &mut ret_val, eb)) };
    ret_val
}
pub(crate) unsafe fn sift_f2s_validate_one(
    heap: *mut sift_abi::HostRel,
    rel: *mut sift_abi::HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    base: *const u8,
    mr: *const c_void,
    snap: *mut sift_abi::HostSnap,
) -> CSiftManifestScopeRef {
    let mut ret_val = CSiftManifestScopeRef::default();
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_validate_one(
                crate::scope::store::prebuilt_refresh::SiftF2bHookValidateOneRunArgs {
                    heap,
                    rel,
                    store,
                    base_ptr: base.cast(),
                    mr,
                    snap,
                    ref_out: &raw mut ret_val,
                    err: eb,
                },
            )
        });
        ret_val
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
        pg_global::result(|| {
            sift_rs_f2b_lineage_fold_add(buf, old_gen, tid, old_granule, old_row, flags)
        });
    }
}
pub unsafe extern "C" fn sift_f2s_lineage_parse_bytes(
    raw: *mut u8,
    len: u64,
    log: *mut CSiftLineageLog,
) -> bool {
    let mut ret_val = false;
    unsafe {
        pg_global::result(|| sift_rs_f2b_lineage_parse_bytes(raw, len, log, &mut ret_val));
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
#[derive(Debug)]
pub struct SiftF2sLineageAttachRunArgs {
    pub rel: *mut sift_abi::HostRel,
    pub part_id: u64,
    pub draft: *mut c_void,
    pub inputs: *const u8,
    pub stride: usize,
    pub nold: i32,
    pub outputs: *const c_void,
    pub nnew: i32,
    pub pure_granule_order: bool,
    pub dead_dropped: u64,
    pub aborted_dropped: u64,
    pub folded_deltas: bool,
    pub fold_buf: *const CSiftLineageFoldBuf,
    pub prep: *mut c_void,
    pub edit: *mut c_void,
    pub rel_ext: *mut *mut c_void,
    pub nrel: *mut i32,
}
pub unsafe fn sift_f2s_lineage_attach_run(
    SiftF2sLineageAttachRunArgs {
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
    }: SiftF2sLineageAttachRunArgs,
) {
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_lineage_attach_run(
                crate::scope::store::lineage::rt::SiftF2bHookLineageAttachRunArgs {
                    rel,
                    pid: part_id,
                    dr: draft,
                    in_p: inputs,
                    st: stride,
                    no: nold,
                    o: outputs,
                    nn: nnew,
                    pgo: pure_granule_order,
                    dd: dead_dropped,
                    ad: aborted_dropped,
                    fd: folded_deltas,
                    fb: fold_buf,
                    pr: prep.cast(),
                    ed: edit,
                    re: rel_ext,
                    nr: nrel,
                    err: eb,
                },
            )
        });
    }
}
pub unsafe fn sift_f2s_lineage_abort(rel: *mut sift_abi::HostRel, prep: *mut c_void) {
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
pub unsafe fn sift_f2s_scope_dependents(rel: *mut sift_abi::HostRel) -> *mut sift_abi::PgList {
    let mut ret_val = ptr::null_mut();
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_scope_dependents(rel, &mut ret_val, eb)
        });
    }
    ret_val.cast()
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
pub unsafe fn sift_f2s_commit_lineage_cas(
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
    g: &mut u32,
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
pub(crate) struct SiftF2sCheckpointDiffArgs {
    pub(crate) heap: *mut sift_abi::HostRel,
    pub(crate) owner: *mut sift_abi::HostRel,
    pub(crate) cfg: *const c_void,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) old: *const c_void,
    pub(crate) write: bool,
    pub(crate) limit: u32,
    pub(crate) out: *mut c_void,
}
pub(crate) unsafe fn sift_f2s_checkpoint_diff(
    SiftF2sCheckpointDiffArgs {
        heap,
        owner,
        cfg,
        snap,
        old,
        write,
        limit,
        out,
    }: SiftF2sCheckpointDiffArgs,
) -> bool {
    let mut ret_val = false;
    unsafe {
        crate::pg_status(owner.cast(), |eb| {
            sift_rs_f2b_checkpoint_diff(
                crate::scope::store::ckpt_diff_rt::SiftF2bHookCheckpointDiffRunArgs {
                    h: heap.cast(),
                    ow: owner.cast(),
                    cfg_ptr: cfg.cast(),
                    sn: snap,
                    old_ptr: old.cast(),
                    wr: write,
                    lim: limit,
                    out_ptr: out.cast(),
                    ok_out: &mut ret_val,
                    err: eb,
                },
            )
        });
    }
    ret_val
}
pub(crate) struct SiftF2sCheckpointDiffPairsArgs<'a0, 'a1> {
    pub(crate) storage: *const c_void,
    pub(crate) heap: *mut sift_abi::HostRel,
    pub(crate) store: *mut sift_pg_table::types::CSiftF2Store,
    pub(crate) cfg: *mut c_void,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) old: *const c_void,
    pub(crate) rb: *const c_void,
    pub(crate) live_rows: u64,
    pub(crate) rebuild_steps: u64,
    pub(crate) changed: *mut c_void,
    pub(crate) edits_out: *mut *mut c_void,
    pub(crate) ranged: &'a0 mut bool,
    pub(crate) fallback_reason_out: &'a1 mut *const core::ffi::c_char,
}
pub(crate) unsafe fn sift_f2s_checkpoint_diff_pairs(
    SiftF2sCheckpointDiffPairsArgs {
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
    }: SiftF2sCheckpointDiffPairsArgs<'_, '_>,
) -> bool {
    let mut ret_val = false;
    unsafe {
        let rel = crate::scope::store::storage_summaries(storage.cast());
        crate::pg_status(rel.cast(), |eb| {
            sift_rs_f2b_checkpoint_diff_pairs(
                crate::scope::store::ckpt_diff_rt::SiftF2bHookCheckpointDiffPairsRunArgs {
                    st_ptr: storage.cast(),
                    h: heap.cast(),
                    store,
                    cfg_ptr: cfg.cast(),
                    sn: snap,
                    old_ptr: old.cast(),
                    rb_ptr: rb.cast(),
                    lr: live_rows,
                    rs_steps: rebuild_steps,
                    ch_ptr: changed.cast(),
                    eo: edits_out,
                    rg: ranged,
                    fb: fallback_reason_out,
                    ok_out: &mut ret_val,
                    err: eb,
                },
            )
        });
    }
    ret_val
}
pub(crate) struct SiftF2sRefreshPartsArgs {
    pub(crate) heap: *mut sift_abi::HostRel,
    pub(crate) rel: *mut sift_abi::HostRel,
    pub(crate) store: *mut sift_pg_table::types::CSiftF2Store,
    pub(crate) cfg: *const c_void,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) pm: *mut c_void,
    pub(crate) mr: *const c_void,
    pub(crate) old: *const crate::cube::abi::SiftScopeMetaC,
    pub(crate) diff: *const CSiftF2PartDiff,
}
pub(crate) unsafe fn sift_f2s_refresh_parts(
    SiftF2sRefreshPartsArgs {
        heap,
        rel,
        store,
        cfg,
        snap,
        pm,
        mr,
        old,
        diff,
    }: SiftF2sRefreshPartsArgs,
) -> *mut crate::scope::store::structs::CScopeParts {
    let mut ret_val = ptr::null_mut();
    unsafe {
        crate::pg_status(rel, |eb| {
            sift_rs_f2b_refresh_parts(
                crate::scope::store::v3_rt::lazy_run_index::SiftF2bHookRefreshPartsRunArgs {
                    h: heap.cast(),
                    rel,
                    st: store,
                    cfg,
                    sn: snap,
                    pm,
                    mr_ptr: mr,
                    old_ptr: old,
                    diff_ptr: diff,
                    out_ptr: &mut ret_val,
                    err: eb,
                },
            )
        });
    }
    ret_val
}
