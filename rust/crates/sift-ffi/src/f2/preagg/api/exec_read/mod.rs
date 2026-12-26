//! Direct Rust orchestration replacing `src/host_pg/f2_preagg_pg_exec.c`
//! (col-delta digest/rowbuf patching, granule read/passthrough/dict-encoding,
//! delta element layout, CD-fold correction collection, and DV state management).

use crate::f2::preagg::pdl_pg::derived_ops::sift_derived_predicate_begin;
use crate::f2::preagg::pdl_pg::preagg_core::sift_host_preagg_repalloc;

#[inline]
unsafe fn sift_f2c_current_mem_ctx() -> *mut HostMemCtx {
    unsafe { (crate::f2::preagg::pdl_pg::preagg_core::sift_f2c_current_mem_ctx()).cast() }
}
#[inline]
unsafe fn sift_derived_predicate_pass(
    p: *const CDerivedPredicate,
    base: *const CDerivedBase,
    rb: *const CRowBuf,
    row: c_int,
    unknown: *mut bool,
) -> bool {
    unsafe {
        crate::f2::preagg::pdl_pg::derived_ops::sift_derived_predicate_pass(
            p,
            base,
            rb.cast(),
            row,
            unknown,
        )
    }
}
#[inline]
unsafe fn sift_dv_mask64(g: *const CDvGran, snap: *mut c_void, words128: *mut u64) -> u16 {
    unsafe { crate::r3_f2_gp_ffi::delvec_ffi::api::sift_dv_mask64(g.cast(), snap, words128) }
}
#[inline]
unsafe fn sift_rowbuf_new(spec: *const CPartSpec) -> *mut CRowBuf {
    unsafe { crate::r3_f2_gp_ffi::rowbuf_ffi::api::sift_rowbuf_new(spec.cast()).cast() }
}

#[inline]
unsafe fn sift_cdi_resize_elem_arr(
    old: *mut c_void,
    elem_sz: usize,
    off: u32,
    old_cnt: u32,
    new_cnt: u32,
    total: u32,
    cx: *mut c_void,
) -> *mut c_void {
    unsafe {
        crate::f2::manifest::fm_entry::sift_cdi_resize_elem_arr(
            old.cast(),
            elem_sz,
            off,
            old_cnt,
            new_cnt,
            total,
            cx.cast(),
        )
    }
}
#[inline]
unsafe fn sift_cdi_walk_group(
    p: *const CColDeltaPatch,
    cb: crate::f2::manifest::col_delta_idx::SiftCdGroupCellFn,
    arg: *mut c_void,
) {
    unsafe { crate::f2::manifest::fm_entry::sift_cdi_walk_group(p.cast(), cb, arg) }
}
#[inline]
unsafe fn sift_hybrid_encode_col_dcodes(
    dict: *const SiftDictEnc,
    col: *const CColIn,
    n: c_int,
) -> *const u32 {
    unsafe {
        (crate::f2d_storage_ffi::compact_core_ffi::hybrid_dict_api::sift_hybrid_encode_col_dcodes(
            dict.cast(),
            col,
            n,
        ))
        .cast()
    }
}
#[inline]
unsafe fn sift_rowbuf_add_granule_cols(
    rb: *mut CRowBuf,
    view: *const CGranuleView,
    layout: *const CPartSpec,
    remap: *const super::abi::CColRemap,
    first: c_int,
    nrows: c_int,
    want: *const bool,
) {
    unsafe {
        crate::r3_f2_gp_ffi::rowbuf_ffi::api::sift_rowbuf_add_granule_cols(
            rb.cast(),
            view.cast(),
            layout.cast(),
            remap.cast(),
            first,
            nrows,
            want,
        )
    }
}
#[inline]
unsafe fn sift_corr_row_init(corr: *mut CCorrRowBuf, rel: *mut c_void, cx: *mut c_void) {
    unsafe {
        crate::f2d_storage_ffi::compact_corr_row_ffi::sift_corr_row_init(
            corr.cast(),
            rel,
            cx.cast(),
        )
    }
}
use crate::f2::manifest::col_delta_overlay::iter::sift_col_delta_gran_map;
use crate::f2::manifest::col_delta_overlay::iter::sift_col_delta_patches_all;
use crate::f2::manifest::col_delta_overlay::iter::sift_col_delta_patches_of;
use crate::f2::preagg::api::delta_merge::sift_preagg_v2_subtract;
use crate::f2::preagg::derived_v4_api::sift_derived_predicate_end;
use crate::f2::preagg::inline_compat::col_delta_patch_next as sift_col_delta_patch_next;
use crate::f2::preagg::inline_compat::pg_memctx_switch as MemoryContextSwitchTo;
use crate::f2d_storage_ffi::compact_corr_row_ffi::sift_corr_row_diff_after_fold;
use crate::f2d_storage_ffi::compact_corr_row_ffi::sift_corr_row_snapshot_before_fold;
use crate::f2d_storage_ffi::part_granule_state_ffi::sift_granule_state_digest_col_patch;
use crate::f2d_storage_ffi::part_granule_state_ffi::sift_granule_state_digest_finish;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_dv_granule;
use crate::r3_f2_gp_ffi::rowbuf_ffi::buf_granule::sift_rowbuf_rows;
use crate::r3_f2as_ffi::store_schema_ops::sift_f2_store_attr_leaves;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_abi::col::SIFT_COLT_BYTEA;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_abi::pg::PG_MAX_ALLOC_SIZE;

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::{SiftPartDesc, host_alloc_bytes};
use crate::f2d_storage_ffi::abi::CColIn;
use crate::r3_f2_pc_ffi::preagg_v2_wire::CPreaggGran;

use super::super::contrib_cd::SiftPreaggCdDigestC;
use super::super::corr::{SiftPreaggCorrFilterC, sift_preagg_apply_corrections};
use super::super::derived_abi::SiftDerivedBuildPrefix;
use super::super::distinct::SiftDictEnc;
#[cfg(feature = "testing")]
use super::super::sift_preagg_refresh_stats;
use super::abi::{
    CArrayLayout, CColDeltaGranMap, CColDeltaPatch, CCorrRowBuf, CDerivedBase, CDerivedPredicate,
    CDv, CDvGran, CF2Store, CGranuleDict, CGranuleView, CPart, CPartSpec, CPreaggDvState,
    CPreaggIndexSpec, CPreaggPartInput, CRowBuf, CStrCell, CTransformPreaggCorrs,
    granule_hdr_chunk,
};
use super::build_read::{sift_preagg_physical_columns, sift_preagg_want_predicate};
use super::stream_img::sift_preagg_image_codes;
use super::{CPreaggDvGran, CPreaggDvPart};

#[allow(unused_imports)]
use crate::abi::consts::SIFT_CD_ATT_TID_REMAP;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_CDCOL_GROUP_REPLACE;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_CDCOL_IS_NULL;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_CHUNK_ELEMS;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_CHUNK_HAS_KINDS;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_CHUNK_HAS_OVERFLOW;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_ENC_MASK;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_ENC_PART_DICT;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_CENC_DICT_CODE;
use crate::f2::preagg::common::SIFT_F2_HOST_TABLE;
const SIFT_CHUNK_GROUP_SHIFT: u32 = 6;
use crate::f2::preagg::common::FIRST_LOW_INVALID_HEAP_ATTNUM;

/// C-ABI mirror of `SiftCell` (`src/col/granule/granule.h`, 56 bytes).
#[allow(unused_imports)]
use crate::abi::sift_types::CSiftCell;

const _: () = assert!(size_of::<CSiftCell>() == 56);

/// C-ABI mirror of `SiftGranuleColDigest` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CGranuleColDigest {
    _head: u64,
    hash_lo: u64,
    hash_hi: u64,
}

const _: () = assert!(size_of::<CGranuleColDigest>() == 24);

#[repr(C)]
struct RowBufGroupPatchCtx {
    rb: *mut CRowBuf,
    want: *const bool,
    row: u16,
    _pad0: u16,
    nrows: u32,
    elem_pcol: i16,
    _pad1: u16,
    elem_off: u32,
    elem_old_cnt: u32,
    elem_new_cnt: u32,
    elem_total: u32,
    elem_span_set: bool,
    _pad2: [u8; 3],
}

unsafe extern "C" {
    pub(crate) fn pnstrdup(in_str: *const c_char, len: usize) -> *mut c_char;
}

#[inline]
pub(super) unsafe fn sift_granule_open_part(
    rel: *mut c_void,
    part: *const CPart,
    bytes: *const c_char,
    len: u32,
    gd: *const CSiftGranuleDesc,
) -> CGranuleView {
    unsafe {
        let v = crate::col::gran::tramps_b::sift_granule_open_part(
            rel,
            part.cast(),
            bytes,
            len,
            gd.cast(),
        );
        core::ptr::read((&raw const v).cast::<CGranuleView>())
    }
}

#[inline]
unsafe fn sift_granule_str_codes(
    v: *const CGranuleView,
    phys: c_int,
    codes: *mut u32,
    isnull: *mut bool,
    gdict: *mut CGranuleDict,
) -> bool {
    unsafe {
        crate::col::gran::tramps_b::sift_granule_str_codes(
            v.cast(),
            phys,
            codes,
            isnull,
            gdict.cast(),
        )
    }
}

#[inline]
unsafe fn sift_granule_tags(v: *const CGranuleView, phys: c_int, tags: *mut u8) -> c_int {
    unsafe { crate::col::gran::tramps_b::sift_granule_tags(v.cast(), phys, tags) }
}

#[inline]
unsafe fn sift_granule_strs_range(
    v: *const CGranuleView,
    phys: c_int,
    from: c_int,
    n: c_int,
    out: *mut CStrCell,
) {
    unsafe {
        crate::col::gran::tramps_b::sift_granule_strs_range(v.cast(), phys, from, n, out.cast());
    }
}

#[inline]
unsafe fn sift_granule_array_layout(
    v: *const CGranuleView,
    len_col: c_int,
    lay: *mut CArrayLayout,
) -> bool {
    unsafe { crate::col::gran::tramps_b::sift_granule_array_layout(v.cast(), len_col, lay.cast()) }
}

use crate::f2::preagg::common::MemoryContextAllocHuge;
use crate::f2::preagg::common::MemoryContextAllocZero;
use crate::f2::preagg::common::MemoryContextReset;
use crate::f2::preagg::common::bms_is_member;
use crate::f2::preagg::common::bms_next_member;
use crate::f2::preagg::common::sift_f2c_phase_visit;
#[allow(dead_code)]
#[inline]
unsafe fn sift_part_read_granule_into(
    rel: *mut c_void,
    part: *const CPart,
    g: u32,
    want: *const bool,
    gd: *const CSiftGranuleDesc,
    dst: *mut c_char,
) {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe {
        crate::f2::preagg::common::sift_part_read_granule_into(
            rel,
            part.cast(),
            g,
            want,
            gd.cast(),
            dst.cast(),
        )
    }
}
#[allow(dead_code)]
#[inline]
unsafe fn sift_granule_chunk_len(v: *const CGranuleView, phys: c_int) -> c_int {
    // SAFETY: delegates to canonical extern "C" declaration in `crate::f2::preagg::common`.
    unsafe { crate::f2::preagg::common::sift_granule_chunk_len(v.cast(), phys) }
}

#[inline]
fn cd_att_bit(attnum: i16) -> u64 {
    1u64 << ((attnum as u32) & 63)
}

#[inline]
unsafe fn f2_delta_attnum(store: *const CF2Store, leaf: c_int) -> i16 {
    // SAFETY: `store` and `store.host` are valid.
    unsafe {
        if (*(*store).host).host_kind == SIFT_F2_HOST_TABLE {
            *(*store).leaf_attno.add(leaf as usize)
        } else {
            (leaf + 1) as i16
        }
    }
}

#[inline]
unsafe fn preagg_input_has_att(
    inputs: *const c_void,
    store: *const CF2Store,
    attno: c_int,
) -> bool {
    // SAFETY: `store` is valid.
    unsafe {
        let mut leaf = -1;
        loop {
            leaf = bms_next_member(inputs, leaf);
            if leaf < 0 {
                return false;
            }
            if c_int::from(*(*store).leaf_attno.add(leaf as usize)) == attno {
                return true;
            }
        }
    }
}

#[inline]
unsafe fn patch_leaf(store: *const CF2Store, attnum: i16) -> c_int {
    if attnum <= 0 || store.is_null() {
        return -1;
    }
    // SAFETY: `store` is valid.
    unsafe {
        if (*(*store).host).host_kind == SIFT_F2_HOST_TABLE {
            if c_int::from(attnum) <= (*store).natts {
                *(*store).att_first.add(attnum as usize)
            } else {
                -1
            }
        } else if c_int::from(attnum - 1) < (*store).ncols {
            c_int::from(attnum - 1)
        } else {
            -1
        }
    }
}

#[inline]
unsafe fn patch_relevant(
    p: *const CColDeltaPatch,
    att_bloom: u64,
    inputs: *const c_void,
    store: *const CF2Store,
) -> bool {
    // SAFETY: `p` is valid.
    unsafe {
        if (*p).attnum == SIFT_CD_ATT_TID_REMAP || (cd_att_bit((*p).attnum) & att_bloom) == 0 {
            return false;
        }
        if inputs.is_null() || store.is_null() {
            return true;
        }
        let leaf = patch_leaf(store, (*p).attnum);
        if leaf < 0 {
            return false;
        }
        bms_is_member(leaf, inputs)
            || ((((*p).flags & SIFT_CDCOL_GROUP_REPLACE) != 0
                || (*(*store).host).host_kind == SIFT_F2_HOST_TABLE)
                && preagg_input_has_att(
                    inputs,
                    store,
                    c_int::from(*(*store).leaf_attno.add(leaf as usize)),
                ))
    }
}

/// Computes the col-delta granule digest for relevant leaves (`cd_granule_digest`).
pub(super) unsafe fn cd_granule_digest_exec(
    gm: *const CColDeltaGranMap,
    att_bloom: u64,
    inputs: *const c_void,
    store: *const CF2Store,
) -> SiftPreaggCdDigestC {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        sift_f2c_phase_visit(66);
        if gm.is_null() || att_bloom == 0 || ((*gm).attnum_bloom & att_bloom) == 0 {
            return SiftPreaggCdDigestC::default();
        }
        let mut it = [0u8; 72];
        let mut cols: *mut CGranuleColDigest = ptr::null_mut();
        let mut ncols = 0u32;
        let mut cap = 0u32;
        let mut any = false;
        sift_col_delta_patches_all(it.as_mut_ptr().cast(), gm.cast());
        loop {
            let p = sift_col_delta_patch_next(it.as_mut_ptr().cast());
            if p.is_null() {
                break;
            }
            if !patch_relevant(p, att_bloom, inputs, store) {
                continue;
            }
            any = true;
            sift_granule_state_digest_col_patch(
                (&raw mut cols).cast(),
                &mut ncols,
                &mut cap,
                p.cast(),
            );
        }
        if !any {
            if !cols.is_null() {
                sift_host_free(cols.cast());
            }
            return SiftPreaggCdDigestC::default();
        }
        let mut h0 = 0u64;
        let mut h1 = 0u64;
        for i in 0..(ncols as usize) {
            let c = cols.add(i);
            sift_granule_state_digest_finish(true, &mut (*c).hash_lo, &mut (*c).hash_hi);
            h0 ^= (*c).hash_lo;
            h1 ^= (*c).hash_hi;
        }
        sift_host_free(cols.cast());
        SiftPreaggCdDigestC {
            delta_cut: (*gm).delta_cut,
            h0: if h0 == 0 && h1 == 0 { 1 } else { h0 },
            h1,
        }
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn rowbuf_write_cell_val(
    rb: *mut CRowBuf,
    leaf_idx: u16,
    idx: u32,
    arr_len: u32,
    kind: c_int,
    isnull: bool,
    tag: u8,
    iv: i64,
    fv: f64,
    s: *const c_char,
    slen: u32,
) {
    // SAFETY: `rb` and its per-column arrays are valid.
    unsafe {
        let li = leaf_idx as usize;
        let iu = idx as usize;
        *(*(*rb).isnull.add(li)).add(iu) = isnull;
        if tag != 0 && (*(*rb).tag.add(li)).is_null() {
            *(*rb).tag.add(li) = MemoryContextAllocZero((*rb).cx, arr_len.max(1) as usize).cast();
        }
        if !(*(*rb).tag.add(li)).is_null() {
            *(*(*rb).tag.add(li)).add(iu) = tag;
        }
        if kind == SIFT_CELL_INT as c_int {
            *(*(*rb).i.add(li)).add(iu) = if isnull { 0 } else { iv };
        } else if kind == SIFT_CELL_F8 as c_int {
            *(*(*rb).f.add(li)).add(iu) = if isnull { 0.0 } else { fv };
        } else {
            *(*(*rb).slen.add(li)).add(iu) = if isnull { 0 } else { slen };
            if isnull {
                *(*(*rb).s.add(li)).add(iu) = ptr::null();
            } else {
                let prev = MemoryContextSwitchTo((*rb).cx);
                *(*(*rb).s.add(li)).add(iu) = pnstrdup(s, slen as usize);
                MemoryContextSwitchTo(prev);
            }
        }
    }
}

unsafe fn rowbuf_elem_parent(rb: *const CRowBuf, leaf_idx: u16) -> i16 {
    // SAFETY: `rb` is valid.
    unsafe {
        if (*rb).parent.is_null() || (*rb).estart.is_null() {
            return -1;
        }
        let pcol = *(*rb).parent.add(leaf_idx as usize);
        if pcol < 0
            || c_int::from(pcol) >= (*rb).ncols
            || (*(*rb).estart.add(pcol as usize)).is_null()
        {
            return -1;
        }
        pcol
    }
}

unsafe extern "C" fn rowbuf_group_cell_cb(
    leaf_idx: u16,
    kind: u32,
    is_elem: bool,
    elem_idx: u32,
    elem_count: u32,
    cell: *const crate::f2::manifest::col_delta_types::CSiftCell,
    arg: *mut c_void,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let g = &mut *arg.cast::<RowBufGroupPatchCtx>();
        let rb = g.rb;
        let li = leaf_idx as usize;
        if c_int::from(leaf_idx) >= (*rb).ncols
            || !*g.want.add(li)
            || (*(*rb).isnull.add(li)).is_null()
        {
            return;
        }
        let (idx, arr_len) = if is_elem {
            let pcol = rowbuf_elem_parent(rb, leaf_idx);
            if pcol < 0 {
                return;
            }
            let al = if elem_idx == 0 {
                let es = *(*rb).estart.add(pcol as usize);
                let off = *es.add(g.row as usize);
                let old_cnt = *es.add(g.row as usize + 1) - off;
                let total = *es.add(g.nrows as usize);
                let new_total = total - old_cnt + elem_count;
                if !g.elem_span_set {
                    g.elem_pcol = pcol;
                    g.elem_off = off;
                    g.elem_old_cnt = old_cnt;
                    g.elem_new_cnt = elem_count;
                    g.elem_total = total;
                    g.elem_span_set = true;
                }
                if elem_count != old_cnt {
                    *(*rb).isnull.add(li) = sift_cdi_resize_elem_arr(
                        (*(*rb).isnull.add(li)).cast(),
                        size_of::<bool>(),
                        off,
                        old_cnt,
                        elem_count,
                        total,
                        (*rb).cx,
                    )
                    .cast();
                    if !(*(*rb).tag.add(li)).is_null() {
                        *(*rb).tag.add(li) = sift_cdi_resize_elem_arr(
                            (*(*rb).tag.add(li)).cast(),
                            size_of::<u8>(),
                            off,
                            old_cnt,
                            elem_count,
                            total,
                            (*rb).cx,
                        )
                        .cast();
                    }
                    let resize_pair =
                        |ptr_slot: *mut *mut *const c_char, len_slot: *mut *mut u32| {
                            *ptr_slot = sift_cdi_resize_elem_arr(
                                (*ptr_slot).cast(),
                                size_of::<*const c_char>(),
                                off,
                                old_cnt,
                                elem_count,
                                total,
                                (*rb).cx,
                            )
                            .cast();
                            *len_slot = sift_cdi_resize_elem_arr(
                                (*len_slot).cast(),
                                size_of::<u32>(),
                                off,
                                old_cnt,
                                elem_count,
                                total,
                                (*rb).cx,
                            )
                            .cast();
                        };
                    let rk = *(*rb).kinds.add(li);
                    if rk == SIFT_CELL_INT as c_int {
                        *(*rb).i.add(li) = sift_cdi_resize_elem_arr(
                            (*(*rb).i.add(li)).cast(),
                            size_of::<i64>(),
                            off,
                            old_cnt,
                            elem_count,
                            total,
                            (*rb).cx,
                        )
                        .cast();
                    } else if rk == SIFT_CELL_F8 as c_int {
                        *(*rb).f.add(li) = sift_cdi_resize_elem_arr(
                            (*(*rb).f.add(li)).cast(),
                            size_of::<f64>(),
                            off,
                            old_cnt,
                            elem_count,
                            total,
                            (*rb).cx,
                        )
                        .cast();
                    } else {
                        resize_pair((*rb).s.add(li), (*rb).slen.add(li));
                    }
                    if !(*(*rb).xpay.add(li)).is_null() {
                        resize_pair((*rb).xpay.add(li), (*rb).xplen.add(li));
                    }
                    *(*rb).nelem.add(li) = new_total;
                    *(*rb).ecap.add(li) = new_total;
                }
                new_total
            } else {
                g.elem_total - g.elem_old_cnt + g.elem_new_cnt
            };
            if elem_count == 0 {
                return;
            }
            (g.elem_off + elem_idx, al)
        } else {
            if elem_idx != 0 {
                return;
            }
            (u32::from(g.row), (*rb).max as u32)
        };
        rowbuf_write_cell_val(
            rb,
            leaf_idx,
            idx,
            arr_len,
            kind as c_int,
            (*cell).isnull,
            (*cell).tag,
            (*cell).i,
            (*cell).f,
            (*cell).s.cast(),
            (*cell).slen,
        );
        let iu = idx as usize;
        if !(*cell).xp.is_null() {
            if (*(*rb).xpay.add(li)).is_null() {
                let cap = arr_len.max(1) as usize;
                *(*rb).xpay.add(li) =
                    MemoryContextAllocZero((*rb).cx, cap * size_of::<*const c_char>()).cast();
                *(*rb).xplen.add(li) =
                    MemoryContextAllocZero((*rb).cx, cap * size_of::<u32>()).cast();
            }
            *(*(*rb).xpay.add(li)).add(iu) = (*cell).xp.cast();
            *(*(*rb).xplen.add(li)).add(iu) = (*cell).xplen;
        } else if !(*(*rb).xpay.add(li)).is_null() {
            *(*(*rb).xpay.add(li)).add(iu) = ptr::null();
            *(*(*rb).xplen.add(li)).add(iu) = 0;
        }
    }
}

/// Applies col-delta patches for one granule onto a `SiftRowBuf` (`cd_apply_rowbuf`).
pub(super) unsafe fn cd_apply_rowbuf_exec(
    rb: *mut CRowBuf,
    store: *const CF2Store,
    gm: *const CColDeltaGranMap,
    want: *const bool,
    nrows: u32,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        sift_f2c_phase_visit(67);
        if gm.is_null() {
            return true;
        }
        let mut git = [0u8; 72];
        sift_col_delta_patches_all(git.as_mut_ptr().cast(), gm.cast());
        loop {
            let p = sift_col_delta_patch_next(git.as_mut_ptr().cast());
            if p.is_null() {
                break;
            }
            if ((*p).flags & SIFT_CDCOL_GROUP_REPLACE) == 0 {
                continue;
            }
            if u32::from((*p).row_ordinal) >= nrows {
                return false;
            }
            let mut ctx = RowBufGroupPatchCtx {
                rb,
                want,
                row: (*p).row_ordinal,
                _pad0: 0,
                nrows,
                elem_pcol: -1,
                _pad1: 0,
                elem_off: 0,
                elem_old_cnt: 0,
                elem_new_cnt: 0,
                elem_total: 0,
                elem_span_set: false,
                _pad2: [0; 3],
            };
            sift_cdi_walk_group(p, rowbuf_group_cell_cb, (&raw mut ctx).cast());
            if ctx.elem_span_set && ctx.elem_new_cnt != ctx.elem_old_cnt {
                let delta = i64::from(ctx.elem_new_cnt) - i64::from(ctx.elem_old_cnt);
                let es = *(*rb).estart.add(ctx.elem_pcol as usize);
                for i in (u32::from(ctx.row) + 1)..=nrows {
                    let cur = i64::from(*es.add(i as usize));
                    *es.add(i as usize) = (cur + delta) as u32;
                }
                *(*rb).nelem.add(ctx.elem_pcol as usize) = *es.add(nrows as usize);
            }
        }
        for leaf in 0..(*rb).ncols {
            let li = leaf as usize;
            if !*want.add(li) {
                continue;
            }
            let attnum = f2_delta_attnum(store, leaf);
            if ((*gm).attnum_bloom & cd_att_bit(attnum)) == 0 {
                continue;
            }
            let mut it = [0u8; 72];
            sift_col_delta_patches_of(it.as_mut_ptr().cast(), gm.cast(), attnum);
            loop {
                let p = sift_col_delta_patch_next(it.as_mut_ptr().cast());
                if p.is_null() {
                    break;
                }
                let isnull = ((*p).flags & SIFT_CDCOL_IS_NULL) != 0;
                if u32::from((*p).row_ordinal) >= nrows {
                    return false;
                }
                if ((*p).flags & SIFT_CDCOL_GROUP_REPLACE) != 0 {
                    continue;
                }
                let pkind = c_int::from(((*p).flags >> 1) & 3);
                if (!(*rb).parent.is_null() && *(*rb).parent.add(li) >= 0)
                    || (!isnull && pkind != *(*rb).kinds.add(li))
                {
                    return false;
                }
                rowbuf_write_cell_val(
                    rb,
                    leaf as u16,
                    u32::from((*p).row_ordinal),
                    (*rb).max as u32,
                    *(*rb).kinds.add(li),
                    isnull,
                    (*p).tag,
                    (*p).val_bits as i64,
                    f64::from_bits((*p).val_bits),
                    (*p).val_bits as usize as *const c_char,
                    u32::from((*p).vlen),
                );
            }
        }
        true
    }
}

unsafe fn selected_rows(
    base: *const CDerivedBase,
    p: *const CDerivedPredicate,
    rb: *const CRowBuf,
    unknown: &mut bool,
) -> *mut bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if (*p).qual.is_null() {
            return ptr::null_mut();
        }
        let n = (*rb).n;
        let selected =
            host_alloc_bytes((n.max(1) as usize) * size_of::<bool>(), false).cast::<bool>();
        for r in 0..n {
            if *unknown {
                break;
            }
            *selected.add(r as usize) = sift_derived_predicate_pass(p, base, rb, r, unknown);
        }
        selected
    }
}

unsafe fn leaf_has_cd_patch(
    store: *const CF2Store,
    gm: *const CColDeltaGranMap,
    leaf: c_int,
) -> bool {
    if gm.is_null() {
        return false;
    }
    // SAFETY: `store` and `gm` are valid.
    unsafe {
        let a0 = f2_delta_attnum(store, leaf);
        if a0 > 0 && ((*gm).attnum_bloom & cd_att_bit(a0)) != 0 {
            return true;
        }
        if !(*store).spec.parent.is_null() {
            let par = *(*store).spec.parent.add(leaf as usize);
            if par >= 0 {
                let ap = f2_delta_attnum(store, c_int::from(par));
                if ap > 0 && ((*gm).attnum_bloom & cd_att_bit(ap)) != 0 {
                    return true;
                }
            }
        }
        let attno = *(*store).leaf_attno.add(leaf as usize) as usize;
        let first_leaf = *(*store).att_first.add(attno);
        let af = f2_delta_attnum(store, first_leaf);
        af > 0 && ((*gm).attnum_bloom & cd_att_bit(af)) != 0
    }
}

unsafe fn try_passthrough_dcode(
    view: *const CGranuleView,
    phys: c_int,
    dict: *const SiftDictEnc,
    col: *mut CColIn,
    n: c_int,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if dict.is_null() || phys < 0 || phys >= c_int::from((*(*view).hdr).nchunks) - 1 {
            return false;
        }
        let cref = granule_hdr_chunk((*view).hdr, (phys + 1) as usize);
        if ((*cref).enc & SIFT_ENC_MASK) != SIFT_CENC_DICT_CODE
            || ((*cref).enc & SIFT_ENC_PART_DICT) == 0
        {
            return false;
        }
        if sift_granule_chunk_len(view, phys) != n {
            return false;
        }
        let cap = n.max(1) as usize;
        let codes = host_alloc_bytes(cap * size_of::<u32>(), false).cast::<u32>();
        let isnull = host_alloc_bytes(cap * size_of::<bool>(), false).cast::<bool>();
        let mut gdict = MaybeUninit::<CGranuleDict>::zeroed().assume_init();
        if !sift_granule_str_codes(view, phys, codes, isnull, &mut gdict)
            || !gdict.part
            || gdict.n != (*dict).n
        {
            return false;
        }
        (*col).dcode = codes;
        (*col).isnull = isnull;
        (*col).s = ptr::null();
        (*col).slen = ptr::null();
        if ((*cref).flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) != 0 {
            let tags = host_alloc_bytes(cap, false);
            let _ = sift_granule_tags(view, phys, tags);
            (*col).tag = tags;
        } else {
            (*col).tag = ptr::null();
        }
        true
    }
}

#[allow(clippy::too_many_arguments)]
unsafe fn encode_dictionaries(
    input: *const CPreaggPartInput,
    spec: *const CPreaggIndexSpec,
    view: *const CGranuleView,
    dicts: *const *const SiftDictEnc,
    images: *mut c_void,
    passthrough: *const bool,
    cols: *mut CColIn,
    nrows: c_int,
    selected: *const bool,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let store = (*(*input).base).store;
        let mut leaf = -1;
        loop {
            leaf = bms_next_member((*spec).dict_leaves, leaf);
            if leaf < 0 {
                break;
            }
            let ul = leaf as usize;
            let col = cols.add(ul);
            let eoff = if (*col).group1 != 0 {
                (*cols.add(((*col).group1 - 1) as usize)).eoff
            } else {
                ptr::null()
            };
            let n = if !eoff.is_null() {
                (*eoff.add(nrows as usize) - *eoff) as c_int
            } else {
                nrows
            };
            if bms_is_member(leaf, (*input).local_dicts) {
                let strip = !(*store).headerless
                    && (*(*(*store).schema).cols.add(ul)).col_type == SIFT_COLT_BYTEA;
                if !sift_preagg_image_codes(
                    images.cast(),
                    leaf,
                    col.cast(),
                    n,
                    if eoff.is_null() {
                        selected
                    } else {
                        ptr::null()
                    },
                    strip,
                    *dicts.add(ul),
                ) {
                    return false;
                }
                continue;
            }
            let phys = if !(*input).remap.is_null() {
                c_int::from(*(*(*input).remap).phys.add(ul))
            } else {
                leaf
            };
            if !passthrough.is_null() && *passthrough.add(ul) {
                if try_passthrough_dcode(view, phys, *dicts.add(ul), col, n) {
                    continue;
                }
            }
            if (*dicts.add(ul)).is_null() {
                return false;
            }
            if (*col).s.is_null() && n > 0 && !passthrough.is_null() && *passthrough.add(ul) {
                let nu = n as usize;
                let sv = host_alloc_bytes(nu * size_of::<CStrCell>(), false).cast::<CStrCell>();
                let sp = host_alloc_bytes(nu * size_of::<*const c_char>(), false)
                    .cast::<*const c_char>();
                let sl = host_alloc_bytes(nu * size_of::<u32>(), false).cast::<u32>();
                let nv = host_alloc_bytes(nu * size_of::<bool>(), false).cast::<bool>();
                (*col).s = sp;
                (*col).slen = sl;
                (*col).isnull = nv;
                sift_granule_strs_range(view, phys, 0, n, sv);
                for r in 0..nu {
                    let sc = &*sv.add(r);
                    *sp.add(r) = sc.p;
                    *sl.add(r) = sc.len;
                    *nv.add(r) = sc.isnull;
                }
            }
            #[cfg(feature = "testing")]
            {
                sift_preagg_refresh_stats.dict_reverse_lookups += 1;
            }
            let dc = sift_hybrid_encode_col_dcodes(*dicts.add(ul), col, n);
            (*col).dcode = dc;
            if dc.is_null() {
                return false;
            }
        }
        true
    }
}

mod gran;
pub(super) use gran::*;
