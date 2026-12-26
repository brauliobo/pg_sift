//! Direct C-ABI entrypoints replacing `src/col/f2/compact/{lineage,transform_draft}.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_wire::tags::SiftSectionTag;

use crate::f2b_scope_ffi::prebuilt_lineage_ffi::CSiftLineageFoldBuf;
use crate::f2d_storage_ffi::abi::{sift_f2d_mcxt_switch, sift_f2d_part_section};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftHybridCtx, CSiftHybridOutGran, CSiftPart, CSiftPartDesc, CSiftPartSpec,
};
use crate::f2d_storage_ffi::compact_digest_ffi::sift_col_lineage_write_allowed;
use crate::f2d_storage_ffi::compact_exec_ffi::CSiftCompactResult;
use crate::f2d_storage_ffi::xform_batch_ffi::{
    sift_rs_lineage_read_part_sections, sift_transform_draft_free,
};
use crate::f2d_storage_ffi::xform_capture_ffi::{
    sift_rs_granule_state_build_full, sift_rs_lineage_build_from_inputs,
    sift_rs_xform_capture_draft_direct, sift_rs_xform_collect_inline_inputs,
};
use crate::f2d_storage_ffi::xform_draft_ffi::{
    CSiftTransformDraft, sift_rs_xform_draft_add_folds, sift_rs_xform_draft_clone,
};
use crate::f2d_storage_ffi::xform_ops_ffi::CSiftCompactLineageView;
use crate::f2d_storage_ffi::xform_resolve_api::{
    sift_transform_resolve_preagg, sift_transform_resolve_preagg_desc, sift_transform_source_gens,
};
use crate::f2d_storage_ffi::xform_root_cache_ffi::CSiftTransformRootView;
use crate::r3_f2_gp_ffi::f2_part_ffi::format_exports::sift_r3_part_open;
use crate::r3_f2_pc_ffi::compact_lineage::{
    sift_rs_code_map_is_identity, sift_rs_lineage_dict_map, sift_rs_lineage_gmap_is_concat,
};
use crate::r3_f2_pc_ffi::compact_skip_ffi::sift_rs_xform_capture_generic;
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

use super::xform_log_api::{
    sift_transform_encode_inline, sift_transform_read_root, sift_transform_root_free,
};

const SIFT_CLNG_GRANULE_CONCAT: u16 = 1u16 << 2;
const SIFT_XFORM_F_EXACT_RUNS: u16 = 1u16 << 3;
use crate::f2::storage::abi::consts::SIFT_F24_LOGICAL_LINEAGE;
const SEC_TRANSFORM_EVENT: u16 = SiftSectionTag::SecTransformEvent as u16;

use super::rust_deps::{sift_f2_store_open, sift_part_open_desc};
use crate::r3_f2_gp_ffi::f2d_rust_hooks::sift_f2d_granule_rows;
use crate::r3_f2_gp_ffi::f2d_rust_hooks_f::sift_f2d_cd_att_bit;

use crate::f2d_storage_ffi::stor_pg::sift_f2d_store_delta_attnum;
unsafe extern "C" {

    pub(crate) fn sift_f2_pg_u64set_add_try(
        set: *mut c_void,
        v: u64,
        err: *mut sift_abi::SiftErrBuf,
    ) -> sift_abi::SiftStatus;
}

#[inline]
unsafe fn sift_f2st_phase_visit(which: c_int) {
    unsafe { crate::f2::storage::abi::sift_f2st_phase_visit(which) };
}
#[inline]
pub(super) unsafe fn sift_xform_pg_visit(tag: c_int) {
    unsafe { sift_f2st_phase_visit(47 + tag) };
}

use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::{
    sift_transform_has_preagg, sift_transform_preagg_caps,
};

use super::pg_leaves::{sift_f2c_fold_vtable, sift_xform_pg_meta_compat_has_lineage};

#[inline]
unsafe fn lineage_gmap_is_concat_c(v: *const CSiftCompactLineageView) -> bool {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        pg_rs_call_out(ptr::null_mut(), false, |ok, eb| {
            sift_rs_lineage_gmap_is_concat(v.cast(), ok, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_compact_lineage_build_hybrid`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_lineage_build_hybrid(
    hx: *const CSiftHybridCtx,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    nrows: u64,
    concat: bool,
    res: *const CSiftCompactResult,
    len_out: *mut u64,
) -> *mut c_void {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        sift_xform_pg_visit(0);
        *len_out = 0;
        let h = &*hx;
        if h.ngens <= 0 || !sift_transform_has_preagg(h.rel) {
            return ptr::null_mut();
        }
        sift_xform_pg_visit(1);
        let all_settled_ok = (*res).aborted_dropped == 0 && h.single_out;
        pg_rs_call_out(h.rel, ptr::null_mut::<u8>(), |out, eb| {
            sift_rs_lineage_build_from_inputs(
                h.rel,
                h.spec.cast(),
                ptr::null(),
                ptr::null(),
                h.in_parts,
                &h.dp,
                ptr::null(),
                h.ngens,
                h.fold,
                all_settled_ok,
                concat,
                grans,
                ng,
                nrows,
                out,
                len_out,
                eb,
            )
        })
        .cast()
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_compact_lineage_build_full`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_compact_lineage_build_full(
    rel: *mut c_void,
    spec: *const CSiftPartSpec,
    at: *const *const CSiftPartDesc,
    src_ngranules: *const u32,
    ngens: c_int,
    dm: *const c_void,
    fold: *mut c_void,
    whole_parts: bool,
    concat: bool,
    out_nrows: u64,
    len_out: *mut u64,
) -> *mut c_void {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        sift_xform_pg_visit(2);
        *len_out = 0;
        if ngens <= 0 || !sift_transform_has_preagg(rel) {
            return ptr::null_mut();
        }
        sift_xform_pg_visit(1);
        pg_rs_call_out(rel, ptr::null_mut::<u8>(), |out, eb| {
            sift_rs_lineage_build_from_inputs(
                rel,
                spec.cast(),
                at,
                src_ngranules,
                ptr::null(),
                ptr::null(),
                dm.cast(),
                ngens,
                fold,
                whole_parts,
                concat,
                ptr::null(),
                0,
                out_nrows,
                out,
                len_out,
                eb,
            )
        })
        .cast()
    }
}

/// # Safety
/// `rel` and `delta_cut` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_folded_bloom_cut(
    rel: *mut c_void,
    fold: *mut c_void,
    delta_cut: *mut u64,
) -> u64 {
    // SAFETY: queries `sift_compact_fold` vtable watermark & folded leaf bits.
    unsafe {
        sift_xform_pg_visit(27);
        *delta_cut = 0;
        let vt = sift_f2c_fold_vtable();
        if fold.is_null() || vt.is_null() {
            return 0;
        }
        let v = &*vt;
        if let Some(fw) = v.folded_watermark {
            *delta_cut = fw(fold);
        }
        let mut bloom = 0u64;
        if let Some(fl) = v.folded_leaves {
            let leaves = fl(fold);
            let store = sift_f2_store_open(rel);
            if !leaves.is_null() && !store.is_null() {
                for c in 0..(*store).ncols {
                    if *leaves.add(c as usize) {
                        bloom |= sift_f2d_cd_att_bit(sift_f2d_store_delta_attnum(store.cast(), c));
                    }
                }
            }
        }
        bloom
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_compact_granule_state_build`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_granule_state_build(
    rel: *mut c_void,
    at: *const *const CSiftPartDesc,
    src_ngranules: *const u32,
    in_parts: *const crate::f2d_storage_ffi::hybrid_emit_ffi::CSiftHybridIn,
    ngens: c_int,
    fold: *mut c_void,
    len_out: *mut u64,
) -> *mut c_void {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        sift_xform_pg_visit(3);
        *len_out = 0;
        let vt = sift_f2c_fold_vtable();
        if ngens <= 0
            || fold.is_null()
            || vt.is_null()
            || (*vt).folded_granule_state.is_none()
            || !sift_transform_has_preagg(rel)
        {
            return ptr::null_mut();
        }
        pg_rs_call_out(rel, ptr::null_mut(), |sec, eb| {
            sift_rs_granule_state_build_full(
                rel,
                at,
                src_ngranules,
                in_parts,
                ngens,
                fold,
                sec,
                len_out,
                eb,
            )
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_compact_granule_state_build_hybrid`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_granule_state_build_hybrid(
    hx: *const CSiftHybridCtx,
    len_out: *mut u64,
) -> *mut c_void {
    // SAFETY: `hx` is valid per C contract.
    unsafe {
        sift_xform_pg_visit(4);
        let h = &*hx;
        sift_compact_granule_state_build(
            h.rel,
            ptr::null(),
            ptr::null(),
            h.in_parts,
            h.ngens,
            h.fold,
            len_out,
        )
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_compact_lineage_read_desc`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_lineage_read_desc(
    rel: *mut c_void,
    desc: *const CSiftPartDesc,
    part_id: u32,
    previous: *const c_void,
    out: *mut CSiftCompactLineageView,
) -> bool {
    // SAFETY: zero live `Drop` locals.
    unsafe {
        *out = zeroed();
        if sift_transform_resolve_preagg_desc(rel, desc, previous, out) {
            if lineage_gmap_is_concat_c(out) {
                (*out).hdr.flags |= u32::from(SIFT_CLNG_GRANULE_CONCAT);
            }
            return true;
        }
        let part = sift_part_open_desc(rel, desc, part_id);
        sift_compact_lineage_read_for_ledger(rel, part, previous, out)
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_compact_lineage_read_for_ledger`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_lineage_read_for_ledger(
    rel: *mut c_void,
    part: *const CSiftPart,
    previous: *const c_void,
    out: *mut CSiftCompactLineageView,
) -> bool {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        sift_xform_pg_visit(5);
        *out = zeroed();
        if sift_transform_resolve_preagg(rel, part, previous, out) {
            if lineage_gmap_is_concat_c(out) {
                (*out).hdr.flags |= u32::from(SIFT_CLNG_GRANULE_CONCAT);
            }
            return true;
        }
        pg_rs_call_out(rel, false, |ok, eb| {
            sift_rs_lineage_read_part_sections(rel, part, out, ok, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_compact_lineage_source_gens`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_lineage_source_gens(
    rel: *mut c_void,
    part: *const CSiftPart,
    gens: *mut c_void,
) {
    // SAFETY: reads lineage view and inserts each source generation into `gens`.
    unsafe {
        sift_xform_pg_visit(6);
        if sift_transform_source_gens(rel, part, gens) {
            return;
        }
        let mut view: CSiftCompactLineageView = zeroed();
        if !sift_compact_lineage_read_for_ledger(rel, part, ptr::null(), &mut view) {
            return;
        }
        for i in 0..view.hdr.nsources as usize {
            let src_gen = (*view.sources.add(i)).src_gen;
            pg_rs_call(rel, |eb| sift_f2_pg_u64set_add_try(gens, src_gen, eb));
        }
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_compact_lineage_dict_map`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_lineage_dict_map(
    v: *const CSiftCompactLineageView,
    src_idx: u32,
    leaf: u16,
    unmapped: *mut bool,
    ncodes: *mut u32,
) -> *const u32 {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        sift_xform_pg_visit(7);
        pg_rs_call_out(ptr::null_mut(), ptr::null(), |codes_ptr, eb| {
            sift_rs_lineage_dict_map(v.cast(), src_idx, leaf, unmapped, ncodes, codes_ptr, eb)
        })
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_compact_code_map_is_identity`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_compact_code_map_is_identity(map: *const u32, n: u32) -> bool {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        sift_xform_pg_visit(8);
        pg_rs_call_out(ptr::null_mut(), true, |ok, eb| {
            sift_rs_code_map_is_identity(map, n, ok, eb)
        })
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn capture_draft_core(
    d: *mut CSiftTransformDraft,
    rel: *mut c_void,
    part_id: u64,
    spec: *const CSiftPartSpec,
    descs: *const *const CSiftPartDesc,
    src_ngranules: *const u32,
    ngens: c_int,
    dm: *const c_void,
    hx: *const CSiftHybridCtx,
    fold: *mut c_void,
    all_settled_ok: bool,
    aborted_removed: bool,
    concat: bool,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    out_desc: *const CSiftPartDesc,
    out_nrows: u64,
) {
    let mut want_dicts = false;
    // SAFETY: zero live `Drop` locals across `pg_rs_call`.
    unsafe {
        sift_transform_preagg_caps(rel, &mut want_dicts, ptr::null_mut());
        sift_transform_draft_free(d);
        if ngens <= 0 || out_desc.is_null() {
            return;
        }
        let allow_v2 = sift_col_lineage_write_allowed(rel);
        let (hx_in, hx_dp) = if !hx.is_null() {
            ((*hx).in_parts as *const _, &(*hx).dp as *const _)
        } else {
            (ptr::null(), ptr::null())
        };
        pg_rs_call(rel, |eb| {
            sift_rs_xform_capture_draft_direct(
                d,
                rel,
                part_id,
                spec.cast(),
                descs,
                src_ngranules,
                hx_in,
                hx_dp,
                dm.cast(),
                ngens,
                fold,
                want_dicts,
                allow_v2,
                all_settled_ok,
                aborted_removed,
                concat,
                grans,
                ng,
                out_desc,
                out_nrows,
                eb,
            )
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_draft_capture_hybrid`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_transform_draft_capture_hybrid(
    d: *mut CSiftTransformDraft,
    hx: *const CSiftHybridCtx,
    grans: *const CSiftHybridOutGran,
    ng: u32,
    nrows: u64,
    concat: bool,
    res: *const CSiftCompactResult,
    out_desc: *const CSiftPartDesc,
) {
    // SAFETY: `hx` and `res` are valid per C contract.
    unsafe {
        sift_xform_pg_visit(9);
        let h = &*hx;
        let r = &*res;
        capture_draft_core(
            d,
            h.rel,
            h.part_id,
            h.spec,
            ptr::null(),
            ptr::null(),
            h.ngens,
            ptr::null(),
            hx,
            h.fold,
            r.aborted_dropped == 0 && h.single_out,
            r.aborted_dropped > 0,
            concat,
            grans,
            ng,
            out_desc,
            nrows,
        );
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_draft_capture_full`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_transform_draft_capture_full(
    d: *mut CSiftTransformDraft,
    rel: *mut c_void,
    spec: *const CSiftPartSpec,
    at: *const *const CSiftPartDesc,
    src_ngranules: *const u32,
    ngens: c_int,
    dm: *const c_void,
    fold: *mut c_void,
    whole_parts: bool,
    concat: bool,
    out_desc: *const CSiftPartDesc,
    out_nrows: u64,
) {
    // SAFETY: forwards to `capture_draft_core`.
    unsafe {
        sift_xform_pg_visit(10);
        capture_draft_core(
            d,
            rel,
            0,
            spec,
            at,
            src_ngranules,
            ngens,
            dm,
            ptr::null(),
            fold,
            whole_parts,
            !whole_parts,
            concat,
            ptr::null(),
            0,
            out_desc,
            out_nrows,
        );
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_capture_inline_full`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_transform_capture_inline_full(
    d: *mut CSiftTransformDraft,
    cx: *mut HostMemCtx,
    rel: *mut c_void,
    spec: *const CSiftPartSpec,
    at: *const *const CSiftPartDesc,
    src_ngranules: *const u32,
    ngens: c_int,
    dm: *const c_void,
    fold: *mut c_void,
    whole_parts: bool,
    concat: bool,
    part_gen: u64,
    out_nrows: u64,
    len_out: *mut u64,
) -> *mut c_void {
    // SAFETY: switches to `cx` during capture, restores caller context before encoding.
    unsafe {
        let grow = sift_f2d_granule_rows();
        let ng = if out_nrows > 0 {
            out_nrows.div_ceil(grow) as u32
        } else {
            0
        };
        let mut tmp: CSiftPartDesc = zeroed();
        tmp.part_gen = part_gen;
        tmp.ngranules = ng;
        let prev = sift_f2d_mcxt_switch(cx);
        sift_transform_draft_capture_full(
            d,
            rel,
            spec,
            at,
            src_ngranules,
            ngens,
            dm,
            fold,
            whole_parts,
            concat,
            &tmp,
            out_nrows,
        );
        sift_f2d_mcxt_switch(prev);
        let mut granule_only = false;
        sift_transform_preagg_caps(rel, ptr::null_mut(), &mut granule_only);
        if granule_only && ((*d).flags & SIFT_XFORM_F_EXACT_RUNS) == 0 {
            (*d).embedded = true;
            *len_out = 0;
            return ptr::null_mut();
        }
        sift_transform_encode_inline(d, ng, len_out)
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_transform_draft_add_folds`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_draft_add_folds(
    d: *mut CSiftTransformDraft,
    fold_buf: *const CSiftLineageFoldBuf,
) {
    // SAFETY: zero live `Drop` locals across `pg_rs_call`.
    unsafe {
        sift_xform_pg_visit(11);
        if d.is_null() || fold_buf.is_null() {
            return;
        }
        let fb = &*fold_buf;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_xform_draft_add_folds(
                d,
                fb.rows.cast(),
                fb.n,
                fb.ndel,
                fb.nupd,
                fb.overflow,
                eb,
            )
        });
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_draft_capture_generic`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_transform_draft_capture_generic(
    d: *mut CSiftTransformDraft,
    rel: *mut c_void,
    part_id: u64,
    inputs: *const c_char,
    stride: usize,
    nold: c_int,
    outputs: *const CSiftPartDesc,
    nnew: c_int,
    pure_granule_order: bool,
    dead_dropped: u64,
    aborted_dropped: u64,
    folded_deltas: bool,
    fold_buf: *const CSiftLineageFoldBuf,
) {
    // SAFETY: zero live `Drop` locals across `pg_rs_call`.
    unsafe {
        sift_xform_pg_visit(12);
        sift_transform_draft_free(d);
        if nold <= 0 {
            return;
        }
        let dr = &mut *d;
        dr.populated = true;
        dr.part_id = part_id;
        dr.nsrc = nold as u32;
        dr.nout = nnew as u32;
        pg_rs_call(rel, |eb| {
            sift_rs_xform_capture_generic(
                inputs.cast(),
                stride,
                nold,
                outputs.cast(),
                nnew,
                pure_granule_order,
                dead_dropped,
                aborted_dropped,
                folded_deltas,
                &mut dr.flags,
                (&raw mut dr.srcs).cast(),
                (&raw mut dr.outs).cast(),
                (&raw mut dr.runs).cast(),
                &mut dr.nruns,
                eb,
            )
        });
        sift_transform_draft_add_folds(d, fold_buf);
    }
}

/// # Safety
/// Caller upholds C-ABI invariants for `sift_transform_draft_clone`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_draft_clone(
    src: *const CSiftTransformDraft,
) -> CSiftTransformDraft {
    // SAFETY: `CSiftTransformDraft` is POD; zero live `Drop` locals across `pg_rs_call_out`.
    unsafe {
        sift_xform_pg_visit(13);
        pg_rs_call_out(ptr::null_mut(), zeroed(), |dst, eb| {
            sift_rs_xform_draft_clone(src, dst, eb)
        })
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_inline_ok`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_inline_ok(
    rel: *mut c_void,
    need_bridge: bool,
    inputs: *const c_char,
    stride: usize,
    nold: c_int,
) -> bool {
    // SAFETY: checks metapage lineage state and input part sections.
    unsafe {
        sift_xform_pg_visit(14);
        if need_bridge || !sift_transform_has_preagg(rel) {
            return false;
        }
        let mut compat = 0u64;
        if sift_xform_pg_meta_compat_has_lineage(rel, &mut compat)
            || (compat & SIFT_F24_LOGICAL_LINEAGE) != 0
        {
            return false;
        }
        for i in 0..nold.max(0) as usize {
            let d = &*inputs.add(i * stride).cast::<CSiftPartDesc>();
            if d.header_blk != INVALID_BLOCK_NUMBER {
                let p = pg_rs_call_out(rel, ptr::null_mut(), |po, eb| {
                    sift_r3_part_open(rel, d.header_blk, d.part_gen, 0, po, eb)
                });
                if !sift_f2d_part_section(p, SEC_TRANSFORM_EVENT).is_null() {
                    return false;
                }
            }
        }
        true
    }
}

/// # Safety
/// Caller upholds PostgreSQL C-ABI invariants for `sift_transform_collect_inline_inputs`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_transform_collect_inline_inputs(
    rel: *mut c_void,
    inputs: *const c_char,
    stride: usize,
    nold: c_int,
    out_drafts: *mut *mut CSiftTransformDraft,
) -> c_int {
    // SAFETY: zero live `Drop` locals across `pg_rs_call_out`; frees `rv` after call.
    unsafe {
        sift_xform_pg_visit(15);
        let mut rv: CSiftTransformRootView = zeroed();
        let has_root = sift_transform_read_root(rel, &mut rv);
        let (out_idx, nout_idx) = if has_root {
            (rv.out_idx, rv.dir_hdr.nout_idx)
        } else {
            (ptr::null(), 0)
        };
        let n = pg_rs_call_out(rel, 0, |n_out, eb| {
            sift_rs_xform_collect_inline_inputs(
                rel, inputs, stride, nold, out_idx, nout_idx, out_drafts, n_out, eb,
            )
        });
        sift_transform_root_free(&mut rv);
        n
    }
}
