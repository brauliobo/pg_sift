use crate::scope::store::pack_open::CSiftManifestScopeRef;
use crate::scope::store::prebuilt_lineage::{
    CSiftLineageFoldBuf, CSiftLineageLog, sift_rs_f2b_commit_lineage_cas, sift_rs_f2b_foreach_summary,
    sift_rs_f2b_lineage_abort, sift_rs_f2b_lineage_attach_run, sift_rs_f2b_lineage_fold_add,
    sift_rs_f2b_lineage_parse_bytes, sift_rs_f2b_lineage_prune, sift_rs_f2b_prebuildable, sift_rs_f2b_scope_dependents,
};
use crate::scope::store::v3_rt::sift_f2b_hook_lazy_slot_load_run;
use core::ffi::c_void;
use core::ptr;
use sift_pg_base::pg::frame::global as pg_global;
pub unsafe extern "C" fn sift_f2_scope_prebuildable(rel: *mut sift_abi::HostRel) -> bool {
    let mut ret_val = false;
    unsafe { crate::pg_try_fn(rel, || sift_rs_f2b_prebuildable(&*rel, &mut ret_val)) };
    ret_val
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
        pg_global::result(|| sift_rs_f2b_lineage_fold_add(buf.as_mut(), old_gen, tid, old_granule, old_row, flags));
    }
}
pub unsafe extern "C" fn sift_f2s_lineage_parse_bytes(raw: *mut u8, len: u64, log: *mut CSiftLineageLog<'_>) -> bool {
    let mut ret_val = false;
    unsafe {
        pg_global::result(|| sift_rs_f2b_lineage_parse_bytes(raw, len, &mut *log, &mut ret_val));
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
        crate::pg_try_fn(rel, || {
            sift_rs_f2b_lineage_attach_run(
                sift_pg_base::pg::held(rel),
                part_id,
                draft.cast(),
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
                prep.cast(),
                &mut *edit.cast(),
                rel_ext,
                nrel,
            )
        });
    }
}
pub unsafe fn sift_f2s_lineage_abort(rel: *mut sift_abi::HostRel, prep: *mut c_void) {
    unsafe { crate::pg_result(rel, || sift_rs_f2b_lineage_abort(&*rel, prep.cast())) };
}
pub unsafe fn sift_f2s_scope_dependents(rel: *mut sift_abi::HostRel) -> *mut sift_abi::PgList {
    let mut ret_val = ptr::null_mut();
    unsafe {
        crate::pg_try_fn(rel, || sift_rs_f2b_scope_dependents(&*rel, &mut ret_val));
    }
    ret_val.cast()
}
pub(crate) unsafe fn sift_f2s_foreach_summary(
    rel: &sift_abi::HostRel,
    func: Option<unsafe extern "C" fn(*const crate::cube::abi::SiftScopeMetaC, *mut c_void)>,
    arg: *mut c_void,
) -> bool {
    let mut ret_val = false;
    unsafe {
        crate::pg_try_fn(rel.as_ptr(), || sift_rs_f2b_foreach_summary(rel, func, arg, &mut ret_val));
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
        crate::pg_try_fn(rel, || {
            sift_rs_f2b_commit_lineage_cas(&*rel, &mut *new_ref, &*old_ref, &mut *rel_ext.cast(), nrel)
        });
    }
}
pub(crate) unsafe fn sift_f2s_lineage_prune(rel: &sift_abi::HostRel) {
    unsafe { crate::pg_result(rel.as_ptr(), || sift_rs_f2b_lineage_prune(rel)) };
}
pub(crate) unsafe fn sift_f2s_lazy_slot_load<'a>(
    p: &'a crate::scope::store::structs::CScopeParts,
    gidx: u32,
    g: &mut u32,
) -> &'a crate::scope::store::structs::CScopeSlot {
    unsafe {
        crate::pg_result_val(p.rel.cast::<sift_abi::HostRel>().as_ref(), || {
            sift_f2b_hook_lazy_slot_load_run(p, gidx, g)
        })
    }
}
