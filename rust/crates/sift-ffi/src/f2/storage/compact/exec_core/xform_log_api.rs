//! Direct C-ABI entrypoints replacing `src/col/f2/compact/{transform_log,transform_log_gc}.c`.

use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use crate::f2d_storage_ffi::abi::CExtent;
use crate::f2d_storage_ffi::abi_structs::{CSiftPart, CSiftTransformEventView};
use crate::f2d_storage_ffi::xform_batch_ffi::{
    sift_rs_xform_read_cached_part_ev, sift_rs_xform_read_event_full, sift_rs_xform_read_part_ev,
};
use crate::f2d_storage_ffi::xform_draft_ffi::CSiftTransformDraft;
use crate::f2d_storage_ffi::xform_gc_ffi::{
    sift_rs_xform_move_event_full, sift_rs_xform_part_blocks_full, sift_rs_xform_prune_full,
    sift_rs_xform_verify_full,
};
use crate::f2d_storage_ffi::xform_log_ffi::{
    CSiftTransformPrepared, CSiftU64SetPrefix, sift_rs_xform_encode_inline_full,
    sift_rs_xform_finish_prepared, sift_rs_xform_prepare_batch_full,
    sift_rs_xform_write_root_merged_part,
};
use crate::f2d_storage_ffi::xform_ops_ffi::sift_rs_xform_max_seq_at_ver;
use crate::f2d_storage_ffi::xform_root_cache_ffi::{
    CSiftManifestScopeRef, CSiftTransformDirEntry, CSiftTransformOutEntry, CSiftTransformRootView,
};
use crate::r3_f2_pc_ffi::compact_xform_ffi::sift_rs_xform_find_output;
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

use super::xform_lineage_api::sift_xform_pg_visit;
pub(crate) use super::xform_rcache_api::{
    find_lineage_ref_try, note_full_sort, note_root_read, note_root_write, open_part_try,
    parse_root_bytes_try, part_blocks_raw_try, rcache_install_or_invalidate, rcache_install_try,
    rcache_lookup_part_try, rcache_lookup_try, read_meta_dir_try, read_root_try, read_sec_raw_try,
    sift_transform_read_root, sift_transform_root_free, with_scratch_mcxt,
};

thread_local! {
    static DEP_HINT_REL: Cell<u32> = const { Cell::new(0) };
    static DEP_HINT_VAL: Cell<bool> = const { Cell::new(false) };
}

#[inline]
unsafe fn sift_f2s_bridge_needed(rel: *mut c_void) -> bool {
    unsafe { crate::f2::scope::store::bridge_rt::sift_f2s_bridge_needed(rel) }
}

#[inline]
unsafe fn sift_f2s_lineage_has_consumers(rel: *mut c_void) -> bool {
    unsafe { crate::f2::scope::store::bridge_rt::sift_f2s_lineage_has_consumers(rel) }
}
use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::{
    sift_transform_has_preagg, sift_xform_pg_has_scope_dep, sift_xform_pg_rel_id,
};

unsafe fn has_derived_dependents(rel: *mut c_void) -> bool {
    // SAFETY: checks preagg and scope dependents on `rel`.
    unsafe { sift_transform_has_preagg(rel) || sift_xform_pg_has_scope_dep(rel) }
}

/// # Safety
/// `rel` must be a valid open PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_dep_hint_begin(rel: *mut c_void) {
    // SAFETY: queries derived dependents and relation OID.
    let (val, oid) = unsafe { (has_derived_dependents(rel), sift_xform_pg_rel_id(rel)) };
    DEP_HINT_VAL.with(|c| c.set(val));
    DEP_HINT_REL.with(|c| c.set(oid));
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_transform_dep_hint_end() {
    DEP_HINT_REL.with(|c| c.set(0));
    DEP_HINT_VAL.with(|c| c.set(false));
}

/// # Safety
/// `rel` must be a valid open PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_needed(rel: *mut c_void) -> bool {
    // SAFETY: queries preagg and scope bridge state on `rel`.
    unsafe { sift_transform_has_preagg(rel) || sift_f2s_bridge_needed(rel) }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_read_event`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_read_event(
    rel: *mut c_void,
    e: *const CSiftTransformDirEntry,
    load_corrs: bool,
    out: *mut CSiftTransformEventView,
) -> bool {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        pg_rs_call_out(rel, false, |ok, eb| {
            sift_rs_xform_read_event_full(rel, e, load_corrs, out, ok, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_read_cached_part_event`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_read_cached_part_event(
    rel: *mut c_void,
    part_gen: u64,
    header_blk: u32,
    out: *mut CSiftTransformEventView,
) -> bool {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        pg_rs_call_out(rel, false, |ok, eb| {
            sift_rs_xform_read_cached_part_ev(rel, part_gen, header_blk, out, ok, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_read_part_event`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_read_part_event(
    rel: *mut c_void,
    part: *const CSiftPart,
    out: *mut CSiftTransformEventView,
) -> bool {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        pg_rs_call_out(rel, false, |ok, eb| {
            sift_rs_xform_read_part_ev(rel, part, out, ok, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_transform_find_output`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_find_output(
    rv: *const CSiftTransformRootView,
    out_gen: u64,
    dst_idx_out: *mut u32,
) -> c_int {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        sift_xform_pg_visit(16);
        let r = &*rv;
        pg_rs_call_out(ptr::null_mut(), -1, |dir_idx, eb| {
            sift_rs_xform_find_output(
                r.out_idx.cast(),
                r.dir_hdr.nout_idx,
                out_gen,
                dir_idx,
                dst_idx_out,
                eb,
            )
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_transform_encode_inline`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_encode_inline(
    d: *mut CSiftTransformDraft,
    ngranules: u32,
    len_out: *mut u64,
) -> *mut c_void {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), ptr::null_mut(), |raw, eb| {
            sift_rs_xform_encode_inline_full(d, ngranules, raw, len_out, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_write_root_part_merged`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_transform_write_root_part_merged(
    rel: *mut c_void,
    next_seq: u64,
    retired_seq: u64,
    prev_dir: *const CSiftTransformDirEntry,
    prev_ndir: u32,
    new_dir: *const CSiftTransformDirEntry,
    nnew_dir: u32,
    prev_out: *const CSiftTransformOutEntry,
    prev_nout: u32,
    new_out: *const CSiftTransformOutEntry,
    nnew_out: u32,
    raw_out: *mut *mut c_void,
    raw_len_out: *mut u64,
) -> CSiftManifestScopeRef {
    // SAFETY: `CSiftManifestScopeRef` is POD; zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        pg_rs_call_out(rel, zeroed(), |sref, eb| {
            sift_rs_xform_write_root_merged_part(
                rel,
                next_seq,
                retired_seq,
                prev_dir,
                prev_ndir,
                new_dir,
                nnew_dir,
                prev_out,
                prev_nout,
                new_out,
                nnew_out,
                sref,
                raw_out,
                raw_len_out,
                eb,
            )
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_prepare_batch`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_prepare_batch(
    rel: *mut c_void,
    drafts: *const CSiftTransformDraft,
    ndrafts: c_int,
) -> CSiftTransformPrepared {
    // SAFETY: `CSiftTransformPrepared` is POD; zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        sift_xform_pg_visit(17);
        if ndrafts <= 0 {
            return zeroed();
        }
        let has_c = sift_f2s_lineage_has_consumers(rel);
        let has_d = if has_c {
            true
        } else if DEP_HINT_REL.with(Cell::get) == sift_xform_pg_rel_id(rel) {
            DEP_HINT_VAL.with(Cell::get)
        } else {
            has_derived_dependents(rel)
        };
        pg_rs_call_out(rel, zeroed(), |prep, eb| {
            sift_rs_xform_prepare_batch_full(rel, drafts, ndrafts, has_c, has_d, prep, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_commit`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_commit(
    rel: *mut c_void,
    prep: *mut CSiftTransformPrepared,
) {
    // SAFETY: zero live `Drop` locals across `pg_rs_call`.
    unsafe { pg_rs_call(rel, |eb| sift_rs_xform_finish_prepared(rel, prep, true, eb)) };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_abort`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_abort(rel: *mut c_void, prep: *mut CSiftTransformPrepared) {
    // SAFETY: zero live `Drop` locals across `pg_rs_call`.
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_xform_finish_prepared(rel, prep, false, eb)
        })
    };
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_part_blocks`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_part_blocks(
    rel: *mut c_void,
    part: *const CSiftPart,
    keep: *const CSiftPart,
    out_ext: *mut *mut CExtent,
    out_n: *mut c_int,
) -> bool {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        sift_xform_pg_visit(18);
        pg_rs_call_out(rel, false, |ok, eb| {
            sift_rs_xform_part_blocks_full(rel, part, keep, out_ext, out_n, ok, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_verify`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_verify(rel: *mut c_void, root_part: *const CSiftPart) {
    // SAFETY: zero live `Drop` locals across `pg_rs_call`.
    unsafe {
        sift_xform_pg_visit(19);
        pg_rs_call(rel, |eb| sift_rs_xform_verify_full(rel, root_part, eb));
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_max_seq_at_version`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_max_seq_at_version(
    rel: *mut c_void,
    max_manifest_version: u64,
) -> u64 {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        sift_xform_pg_visit(20);
        let mut rv: CSiftTransformRootView = zeroed();
        if max_manifest_version == 0 || !sift_transform_read_root(rel, &mut rv) {
            return 0;
        }
        let max_seq = pg_rs_call_out(rel, 0u64, |seq, eb| {
            sift_rs_xform_max_seq_at_ver(rv.dir, rv.dir_hdr.ndir, max_manifest_version, seq, eb)
        });
        sift_transform_root_free(&mut rv);
        max_seq
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_prune`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_prune(
    rel: *mut c_void,
    named: *mut CSiftU64SetPrefix,
    min_preagg_version: u64,
    min_corr_ack_seq: u64,
) {
    // SAFETY: zero live `Drop` locals across `pg_rs_call`.
    unsafe {
        sift_xform_pg_visit(21);
        pg_rs_call(rel, |eb| {
            sift_rs_xform_prune_full(rel, named, min_preagg_version, min_corr_ack_seq, eb)
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_move_event`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_move_event(
    rel: *mut c_void,
    slot: u32,
    part_gen: u64,
    header: u32,
    cut: u32,
    to: *const CExtent,
    nto: c_int,
) -> bool {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        pg_rs_call_out(rel, false, |applied, eb| {
            sift_rs_xform_move_event_full(rel, slot, part_gen, header, cut, to, nto, applied, eb)
        })
    }
}
