use crate::f2::storage::abi::base::CExtent;
use crate::f2::storage::abi::structs::{CSiftPart, CSiftTransformEventView};
use crate::f2::storage::common::pg_rs_call_out;
use crate::f2::storage::compact::xform::batch::sift_rs_xform_read_part_ev;
use crate::f2::storage::compact::xform::draft::CSiftTransformDraft;
use crate::f2::storage::compact::xform::gc::{
    SiftRsXformMoveEventFullArgs, sift_rs_xform_move_event_full, sift_rs_xform_part_blocks_full,
    sift_rs_xform_prune_full,
};
use crate::f2::storage::compact::xform::log::{
    CSiftTransformPrepared, CSiftU64SetPrefix, sift_rs_xform_encode_inline_full,
    sift_rs_xform_finish_prepared, sift_rs_xform_prepare_batch_full,
};
use crate::f2::storage::compact::xform::ops::sift_rs_xform_max_seq_at_ver;
use crate::f2::storage::compact::xform::root_cache::CSiftTransformRootView;
use crate::storage::compact::runner::xform_lineage_api::sift_xform_pg_visit;
pub(crate) use crate::storage::compact::runner::xform_rcache_api::{
    RcacheInstallTryArgs, RcacheLookupTryArgs, find_lineage_ref_try, note_full_sort,
    note_root_read, note_root_write, open_part_try, parse_root_bytes_try, part_blocks_raw_try,
    rcache_install_or_invalidate, rcache_install_try, rcache_lookup_part_try, rcache_lookup_try,
    read_meta_dir_try, read_root_try, read_sec_raw_try, with_scratch_mcxt,
};
pub use crate::storage::compact::runner::xform_rcache_api::{
    sift_transform_read_root, sift_transform_root_free,
};
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::frame::{pg_result, pg_result_out};
use sift_pg_base::zero::FromZeros;
sift_pg_base::pg_backend_local! {
    static DEP_HINT_REL: Cell<u32> = const { Cell::new(0) };
    static DEP_HINT_VAL: Cell<bool> = const { Cell::new(false) };
}
use crate::f2::storage::compact::runner::batch_api::sift_f2s_bridge_needed;
#[inline]
unsafe fn sift_f2s_lineage_has_consumers(rel: *mut sift_abi::HostRel) -> bool {
    unsafe { crate::host::sift_f2s_lineage_has_consumers(rel.cast()) }
}
use crate::f2::storage::compact::runner::f2cv_op::{
    sift_transform_has_preagg, sift_xform_pg_has_scope_dep, sift_xform_pg_rel_id,
};
unsafe fn has_derived_dependents(rel: *mut sift_abi::HostRel) -> bool {
    unsafe { sift_transform_has_preagg(rel) || sift_xform_pg_has_scope_dep(rel) }
}
pub unsafe fn sift_transform_dep_hint_begin(rel: *mut sift_abi::HostRel) {
    let (val, oid) = unsafe { (has_derived_dependents(rel), sift_xform_pg_rel_id(rel)) };
    DEP_HINT_VAL.with(|c| c.set(val));
    DEP_HINT_REL.with(|c| c.set(oid));
}
pub fn sift_transform_dep_hint_end() {
    DEP_HINT_REL.with(|c| c.set(0));
    DEP_HINT_VAL.with(|c| c.set(false));
}
pub unsafe fn sift_transform_needed(rel: *mut sift_abi::HostRel) -> bool {
    unsafe { sift_transform_has_preagg(rel) || sift_f2s_bridge_needed(rel) }
}
pub unsafe fn sift_transform_read_part_event(
    rel: *mut sift_abi::HostRel,
    part: *const CSiftPart,
    out: *mut CSiftTransformEventView,
) -> bool {
    unsafe {
        pg_rs_call_out(rel, false, |ok, eb| {
            sift_rs_xform_read_part_ev(rel, part, out, ok, eb)
        })
    }
}
pub unsafe fn sift_transform_encode_inline(
    d: *mut CSiftTransformDraft,
    ngranules: u32,
    len_out: &mut u64,
) -> *mut c_void {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |raw| {
            sift_rs_xform_encode_inline_full(d, ngranules, raw, len_out)
        })
    }
}
pub unsafe fn sift_transform_prepare_batch(
    rel: *mut sift_abi::HostRel,
    drafts: *const CSiftTransformDraft,
    ndrafts: c_int,
) -> CSiftTransformPrepared {
    unsafe {
        sift_xform_pg_visit(17);
        if ndrafts <= 0 {
            return FromZeros::new_zeroed();
        }
        let has_c = sift_f2s_lineage_has_consumers(rel);
        let has_d = if has_c {
            true
        } else if DEP_HINT_REL.with(Cell::get) == sift_xform_pg_rel_id(rel) {
            DEP_HINT_VAL.with(Cell::get)
        } else {
            has_derived_dependents(rel)
        };
        pg_result_out(rel, FromZeros::new_zeroed(), |prep| {
            sift_rs_xform_prepare_batch_full(rel, drafts, ndrafts, has_c, has_d, prep)
        })
    }
}
pub unsafe fn sift_transform_commit(
    rel: *mut sift_abi::HostRel,
    prep: *mut CSiftTransformPrepared,
) {
    unsafe { pg_result(rel, || sift_rs_xform_finish_prepared(rel, prep, true)) };
}
pub unsafe fn sift_transform_abort(rel: *mut sift_abi::HostRel, prep: *mut CSiftTransformPrepared) {
    unsafe { pg_result(rel, || sift_rs_xform_finish_prepared(rel, prep, false)) };
}
pub unsafe fn sift_transform_part_blocks(
    rel: *mut sift_abi::HostRel,
    part: *const CSiftPart,
    keep: *const CSiftPart,
    out_ext: &mut *mut CExtent,
    out_n: &mut c_int,
) -> bool {
    unsafe {
        sift_xform_pg_visit(18);
        pg_result_out(rel, false, |ok| {
            sift_rs_xform_part_blocks_full(rel, part, keep, out_ext, out_n, ok)
        })
    }
}
pub unsafe fn sift_transform_max_seq_at_version(
    rel: *mut sift_abi::HostRel,
    max_manifest_version: u64,
) -> u64 {
    unsafe {
        sift_xform_pg_visit(20);
        let mut rv: CSiftTransformRootView = FromZeros::new_zeroed();
        if max_manifest_version == 0 || !sift_transform_read_root(rel, &mut rv) {
            return 0;
        }
        let max_seq = pg_result_out(rel, 0u64, |seq| {
            sift_rs_xform_max_seq_at_ver(
                opt_slice(rv.dir, rv.dir_hdr.ndir as usize),
                max_manifest_version,
                seq,
            )
        });
        sift_transform_root_free(&mut rv);
        max_seq
    }
}
pub unsafe fn sift_transform_prune(
    rel: *mut sift_abi::HostRel,
    named: *mut CSiftU64SetPrefix,
    min_preagg_version: u64,
    min_corr_ack_seq: u64,
) {
    unsafe {
        sift_xform_pg_visit(21);
        pg_result(rel, || {
            sift_rs_xform_prune_full(rel, named, min_preagg_version, min_corr_ack_seq)
        });
    }
}
pub unsafe extern "C" fn sift_transform_move_event(
    rel: *mut sift_abi::HostRel,
    slot: u32,
    part_gen: u64,
    header: u32,
    cut: u32,
    to: *const CExtent,
    nto: c_int,
) -> bool {
    unsafe {
        pg_result_out(rel, false, |applied| {
            sift_rs_xform_move_event_full(SiftRsXformMoveEventFullArgs {
                rel,
                slot,
                gen_val: part_gen,
                header,
                cut,
                to,
                nto,
                applied_out: applied,
            })
        })
    }
}
