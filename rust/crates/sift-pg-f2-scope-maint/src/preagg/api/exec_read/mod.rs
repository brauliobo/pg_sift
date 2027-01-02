use super::super::corr::{SiftPreaggCorrFilterC, sift_preagg_apply_corrections};
use super::super::dict::dict_enc_strings;
use super::super::distinct::SiftDictEnc;
use super::super::images::{Images, StringRows};
#[cfg(feature = "testing")]
use super::super::sift_preagg_refresh_stats;
use super::abi::{
    CArrayLayout, CColDeltaGranMap, CColDeltaPatch, CDerivedBase, CDerivedPredicate, CDv, CDvGran, CF2Store,
    CGranuleDict, CGranuleView, CPart, CPreaggIndexSpec, CPreaggPartInput, CRowBuf, CStrCell, CorrRows,
    granule_hdr_chunk,
};
use super::build_read::sift_preagg_physical_columns;
use crate::abi::consts::{
    SIFT_CD_ATT_TID_REMAP, SIFT_CDCOL_GROUP_REPLACE, SIFT_CDCOL_IS_NULL, SIFT_CHUNK_ELEMS, SIFT_CHUNK_HAS_KINDS,
    SIFT_CHUNK_HAS_OVERFLOW, SIFT_ENC_MASK, SIFT_ENC_PART_DICT,
};
/// C-ABI mirror of `SiftCell` (`src/col/granule/granule.h`, 56 bytes).
use crate::abi::sift_types::CSiftCell;
use crate::abi::sift_types::CSiftPartSpec;
use crate::f2::preagg::api::am::sift_f2c_current_mem_ctx;
use crate::f2::preagg::common::host_alloc_array;
use crate::host::sift_cdi_walk_group;
use crate::host::{sift_dv_mask64, sift_rowbuf_new};
use sift_pg_base::pg::error::callback_result;
use sift_pg_base::pg::mem::alloc_typed;
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::pnstrdup;

use crate::f2::consts::{SIFT_CENC_DICT_CODE, SIFT_CHUNK_GROUP_SHIFT};
use crate::f2::preagg::api::delta_merge::sift_preagg_v2_subtract;
use crate::f2::preagg::common::{FIRST_LOW_INVALID_HEAP_ATTNUM, SIFT_F2_HOST_TABLE};
use crate::f2::preagg::part::col_delta_patch_next as sift_col_delta_patch_next;
use crate::host::sift_rowbuf_add_granule_cols;
use crate::host::{
    sift_col_delta_gran_map, sift_col_delta_patches_all, sift_col_delta_patches_of, sift_corr_row_diff_after_fold,
    sift_corr_row_snapshot_before_fold, sift_dv_granule, sift_f2_store_attr_leaves,
    sift_granule_state_digest_col_patch, sift_rowbuf_rows,
};
use crate::shared::{CColIn, CPreaggGran, SiftPartDesc};
use core::ffi::{c_char, c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::agg::{SIFT_CELL_F8, SIFT_CELL_INT};
use sift_abi::col::SIFT_COLT_BYTEA;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_f2_preagg::cd_stamp::CdDigest;
use sift_f2_preagg::image::dict_find_sorted;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef};
const _: () = assert!(size_of::<CSiftCell>() == 56);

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
#[inline]
pub(super) unsafe fn sift_granule_open_part(
    rel: Option<&sift_abi::HostRel>,
    part: *const CPart,
    bytes: *const c_char,
    len: u32,
    gd: *const CSiftGranuleDesc,
) -> CGranuleView {
    unsafe {
        let v = crate::host::sift_granule_open_part(
            rel.map_or(ptr::null_mut(), |r| r.as_ptr()),
            part.cast(),
            bytes,
            len,
            gd.cast(),
        );
        core::ptr::read(&raw const v)
    }
}
use crate::host::sift_granule_tags;
#[inline]
fn sift_granule_array_layout(v: &CGranuleView, len_col: c_int, lay: &mut CArrayLayout) -> bool {
    unsafe { crate::host::sift_granule_array_layout(ptr::from_ref(v).cast(), len_col, ptr::from_mut(lay).cast()) }
}
use crate::f2::preagg::common::{MemoryContextAllocZero, MemoryContextReset, bms_is_member, sift_f2c_phase_visit};
#[inline]
unsafe fn sift_part_read_granule_into(
    rel: Option<&sift_abi::HostRel>,
    part: *const CPart,
    g: u32,
    want: *const bool,
    gd: *const CSiftGranuleDesc,
    dst: *mut c_char,
) {
    unsafe { crate::f2::preagg::common::sift_part_read_granule_into(rel, part.cast(), g, want, gd.cast(), dst) }
}
use crate::f2::preagg::common::sift_granule_chunk_len;
use crate::host::granule_cd_att_bit as cd_att_bit;
#[inline]
fn f2_delta_attnum(store: &CF2Store, leaf: c_int) -> i16 {
    unsafe {
        let store = &*store;
        if (*store.host).host_kind == SIFT_F2_HOST_TABLE {
            *store.leaf_attno.add(leaf as usize)
        } else {
            (leaf + 1) as i16
        }
    }
}
#[inline]
fn preagg_input_has_att(inputs: Option<&sift_abi::PgBitmapset>, store: &CF2Store, attno: c_int) -> bool {
    unsafe {
        sift_pg_base::pg::ast::bms_iter(inputs.map_or(::core::ptr::null(), |r| r.as_ptr().cast_const()).cast())
            .any(|leaf| c_int::from(*(*store).leaf_attno.add(leaf as usize)) == attno)
    }
}
#[inline]
fn patch_leaf(store: Option<&CF2Store>, attnum: i16) -> c_int {
    let Some(store) = store else {
        return -1;
    };
    if attnum <= 0 {
        return -1;
    }
    unsafe {
        let store = &*store;
        if (*store.host).host_kind == SIFT_F2_HOST_TABLE {
            if c_int::from(attnum) <= store.natts { *store.att_first.add(attnum as usize) } else { -1 }
        } else if c_int::from(attnum - 1) < store.ncols {
            c_int::from(attnum - 1)
        } else {
            -1
        }
    }
}
#[inline]
fn patch_relevant(
    p: &CColDeltaPatch,
    att_bloom: u64,
    inputs: Option<&sift_abi::PgBitmapset>,
    store: Option<&CF2Store>,
) -> bool {
    unsafe {
        let p = &*p;
        if p.attnum == SIFT_CD_ATT_TID_REMAP || (cd_att_bit(p.attnum) & att_bloom) == 0 {
            return false;
        }
        let Some(store) = store else {
            return true;
        };
        if inputs.is_none() {
            return true;
        }
        let leaf = patch_leaf(Some(store), p.attnum);
        if leaf < 0 {
            return false;
        }
        bms_is_member(leaf, inputs.map_or(::core::ptr::null(), |r| r.as_ptr().cast_const()))
            || (((p.flags & SIFT_CDCOL_GROUP_REPLACE) != 0 || (*(*store).host).host_kind == SIFT_F2_HOST_TABLE)
                && preagg_input_has_att(inputs, store, c_int::from(*(*store).leaf_attno.add(leaf as usize))))
    }
}
pub(super) fn cd_granule_digest_exec(
    gm: Option<&CColDeltaGranMap>,
    att_bloom: u64,
    inputs: Option<&sift_abi::PgBitmapset>,
    store: Option<&CF2Store>,
) -> CdDigest {
    unsafe {
        sift_f2c_phase_visit(66);
        let Some(gm) = gm else {
            return CdDigest::default();
        };
        if att_bloom == 0 || (gm.attnum_bloom & att_bloom) == 0 {
            return CdDigest::default();
        }
        let mut it = [0u8; 72];
        let mut cols = Vec::new();
        sift_col_delta_patches_all(it.as_mut_ptr().cast(), ptr::from_ref(gm).cast());
        loop {
            let p = sift_col_delta_patch_next(it.as_mut_ptr().cast());
            if p.is_null() {
                break;
            }
            if !patch_relevant(&*p, att_bloom, inputs, store) {
                continue;
            }
            sift_granule_state_digest_col_patch(&mut cols, &*p);
        }
        if cols.is_empty() {
            return CdDigest::default();
        }
        let (mut h0, mut h1) = (0u64, 0u64);
        for c in cols {
            let (lo, hi) = sift_f2_part::granule_state::finish_digest((c.hash_lo, c.hash_hi));
            h0 ^= lo;
            h1 ^= hi;
        }
        CdDigest { delta_cut: gm.delta_cut, h0: if h0 == 0 && h1 == 0 { 1 } else { h0 }, h1 }
    }
}
fn rowbuf_write_cell_val(
    rb: &mut CRowBuf,
    leaf_idx: u16,
    idx: u32,
    arr_len: u32,
    kind: c_int,
    isnull: bool,
    tag: u8,
    iv: i64,
    fv: f64,
    s: Option<&[u8]>,
) {
    unsafe {
        let rb = &*rb;
        let (li, iu) = (leaf_idx as usize, idx as usize);
        *(*rb.isnull.add(li)).add(iu) = isnull;
        if tag != 0 && (*rb.tag.add(li)).is_null() {
            *rb.tag.add(li) = MemoryContextAllocZero(rb.cx.cast(), arr_len.max(1) as usize).cast();
        }
        if !(*rb.tag.add(li)).is_null() {
            *(*rb.tag.add(li)).add(iu) = tag;
        }
        if kind == SIFT_CELL_INT as i32 {
            *(*rb.i.add(li)).add(iu) = if isnull { 0 } else { iv };
        } else if kind == SIFT_CELL_F8 as i32 {
            *(*rb.f.add(li)).add(iu) = if isnull { 0.0 } else { fv };
        } else {
            let bytes = s.unwrap_or(&[]);
            *(*rb.slen.add(li)).add(iu) = if isnull { 0 } else { bytes.len() as u32 };
            if isnull {
                *(*rb.s.add(li)).add(iu) = ptr::null();
            } else {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(rb.cx.cast());
                *(*rb.s.add(li)).add(iu) = pnstrdup(bytes.as_ptr().cast(), bytes.len());
                drop(_mcxt);
            }
        }
    }
}
fn rowbuf_elem_parent(rb: &CRowBuf, leaf_idx: u16) -> i16 {
    unsafe {
        let rb = &*rb;
        if rb.parent.is_null() || rb.estart.is_null() {
            return -1;
        }
        let pcol = *rb.parent.add(leaf_idx as usize);
        if pcol < 0 || c_int::from(pcol) >= rb.ncols || (*rb.estart.add(pcol as usize)).is_null() {
            return -1;
        }
        pcol
    }
}
/// Moves column array `*slot` into a copy whose elements `off..off + old_cnt` of `total` become `new_cnt` long.
fn resize_elem_slot<T: Copy + sift_pg_base::zero::FromZeros>(
    rb: &CRowBuf,
    slot: &mut *mut T,
    span: (u32, u32, u32, u32),
) {
    unsafe {
        let src = (!(*slot).is_null()).then(|| sift_pg_base::guard::opt_slice(*slot, span.3 as usize));
        *slot = crate::host::sift_cdi_resize_elem_arr(src, span, sift_pg_base::pg::context(rb.cx.cast())).as_mut_ptr();
    }
}
unsafe extern "C" fn rowbuf_group_cell_cb(
    leaf_idx: u16,
    kind: u32,
    is_elem: bool,
    elem_idx: u32,
    elem_count: u32,
    cell: *const sift_pg_base::abi::sift_types::CSiftCell,
    arg: *mut c_void,
) {
    unsafe {
        let cell = &*cell;
        let g = &mut *arg.cast::<RowBufGroupPatchCtx>();
        let (rb, li) = (g.rb, leaf_idx as usize);
        if c_int::from(leaf_idx) >= (&*rb).ncols || !*g.want.add(li) || (*(&*rb).isnull.add(li)).is_null() {
            return;
        }
        let (idx, arr_len) = if is_elem {
            let pcol = rowbuf_elem_parent(&*rb, leaf_idx);
            if pcol < 0 {
                return;
            }
            let al = if elem_idx == 0 {
                let rb_ref = &*rb;
                let es = *rb_ref.estart.add(pcol as usize);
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
                    let span = (off, old_cnt, elem_count, total);
                    resize_elem_slot(rb_ref, &mut *rb_ref.isnull.add(li), span);
                    if !(*rb_ref.tag.add(li)).is_null() {
                        resize_elem_slot(rb_ref, &mut *rb_ref.tag.add(li), span);
                    }
                    let rk = *rb_ref.kinds.add(li);
                    if rk == SIFT_CELL_INT as i32 {
                        resize_elem_slot(rb_ref, &mut *rb_ref.i.add(li), span);
                    } else if rk == SIFT_CELL_F8 as i32 {
                        resize_elem_slot(rb_ref, &mut *rb_ref.f.add(li), span);
                    } else {
                        resize_elem_slot(rb_ref, &mut *rb_ref.s.add(li), span);
                        resize_elem_slot(rb_ref, &mut *rb_ref.slen.add(li), span);
                    }
                    if !(*rb_ref.xpay.add(li)).is_null() {
                        resize_elem_slot(rb_ref, &mut *rb_ref.xpay.add(li), span);
                        resize_elem_slot(rb_ref, &mut *rb_ref.xplen.add(li), span);
                    }
                    *rb_ref.nelem.add(li) = new_total;
                    *rb_ref.ecap.add(li) = new_total;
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
            (u32::from(g.row), (&*rb).max as u32)
        };
        let s_bytes = (!cell.isnull && kind != SIFT_CELL_INT && kind != SIFT_CELL_F8)
            .then(|| opt_slice(cell.s.cast::<u8>(), cell.slen as usize));
        rowbuf_write_cell_val(
            &mut *rb,
            leaf_idx,
            idx,
            arr_len,
            kind as i32,
            cell.isnull,
            cell.tag,
            cell.i,
            cell.f,
            s_bytes,
        );
        let iu = idx as usize;
        if !cell.xp.is_null() {
            let rb_ref = &*rb;
            if (*rb_ref.xpay.add(li)).is_null() {
                let cap = arr_len.max(1) as usize;
                *rb_ref.xpay.add(li) =
                    MemoryContextAllocZero(rb_ref.cx.cast(), cap * size_of::<*const c_char>()).cast();
                *rb_ref.xplen.add(li) = MemoryContextAllocZero(rb_ref.cx.cast(), cap * size_of::<u32>()).cast();
            }
            *(*rb_ref.xpay.add(li)).add(iu) = cell.xp;
            *(*rb_ref.xplen.add(li)).add(iu) = cell.xplen;
        } else if !(*(&*rb).xpay.add(li)).is_null() {
            let rb_ref = &*rb;
            *(*rb_ref.xpay.add(li)).add(iu) = ptr::null();
            *(*rb_ref.xplen.add(li)).add(iu) = 0;
        }
    }
}
pub(super) fn cd_apply_rowbuf_exec(
    rb: &mut CRowBuf,
    store: &CF2Store,
    gm: Option<&CColDeltaGranMap>,
    wanted: &[bool],
    nrows: u32,
) -> bool {
    unsafe {
        sift_f2c_phase_visit(67);
        let Some(gm) = gm else {
            return true;
        };
        let mut git = [0u8; 72];
        sift_col_delta_patches_all(git.as_mut_ptr().cast(), ptr::from_ref(gm).cast());
        loop {
            let Some(p) = sift_col_delta_patch_next(git.as_mut_ptr().cast()).as_ref() else {
                break;
            };
            if (p.flags & SIFT_CDCOL_GROUP_REPLACE) == 0 {
                continue;
            }
            if u32::from(p.row_ordinal) >= nrows {
                return false;
            }
            let mut ctx = RowBufGroupPatchCtx {
                rb,
                want: wanted.as_ptr(),
                row: p.row_ordinal,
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
                let rb_ref = &*rb;
                let es = *rb_ref.estart.add(ctx.elem_pcol as usize);
                let offsets = sift_pg_base::guard::opt_slice_mut(es, nrows as usize + 1);
                for offset in &mut offsets[ctx.row as usize + 1..] {
                    *offset = (i64::from(*offset) + delta) as u32;
                }
                *rb_ref.nelem.add(ctx.elem_pcol as usize) = offsets[nrows as usize];
            }
        }
        for (li, &needed) in wanted.iter().enumerate() {
            let leaf = li as i32;
            if !needed {
                continue;
            }
            let attnum = f2_delta_attnum(store, leaf);
            if (gm.attnum_bloom & cd_att_bit(attnum)) == 0 {
                continue;
            }
            let mut it = [0u8; 72];
            sift_col_delta_patches_of(
                &mut *it.as_mut_ptr().cast(),
                ptr::from_ref(gm)
                    .cast::<sift_pg_f2_storage::manifest::col_delta_overlay::CSiftColDeltaGranMap>()
                    .as_ref(),
                attnum,
            );
            loop {
                let Some(p) = sift_col_delta_patch_next(it.as_mut_ptr().cast()).as_ref() else {
                    break;
                };
                let isnull = (p.flags & SIFT_CDCOL_IS_NULL) != 0;
                if u32::from(p.row_ordinal) >= nrows {
                    return false;
                }
                if (p.flags & SIFT_CDCOL_GROUP_REPLACE) != 0 {
                    continue;
                }
                let pkind = c_int::from((p.flags >> 1) & 3);
                let rb_ref = &*rb;
                if !rb_ref.parent.is_null() && opt_slice(rb_ref.parent, wanted.len())[li] >= 0 {
                    return false;
                }
                let kind = opt_slice(rb_ref.kinds, wanted.len())[li];
                if !isnull && pkind != kind {
                    return false;
                }
                let s_bytes = (!isnull && kind != SIFT_CELL_INT as i32 && kind != SIFT_CELL_F8 as i32).then(|| {
                    opt_slice(core::ptr::with_exposed_provenance::<u8>(p.val_bits as usize), usize::from(p.vlen))
                });
                rowbuf_write_cell_val(
                    rb,
                    leaf as u16,
                    u32::from(p.row_ordinal),
                    rb_ref.max as u32,
                    kind,
                    isnull,
                    p.tag,
                    p.val_bits as i64,
                    f64::from_bits(p.val_bits),
                    s_bytes,
                );
            }
        }
        true
    }
}
fn selected_rows(base: &CDerivedBase, p: &CDerivedPredicate, rb: &CRowBuf, unknown: &mut bool) -> *mut bool {
    unsafe {
        if p.qual.is_null() {
            return ptr::null_mut();
        }
        let n = rb.n;
        let selected = callback_result(alloc_typed::<bool>(n.max(1) as usize, false));
        let rows = sift_pg_base::guard::opt_slice_mut(selected.cast::<MaybeUninit<bool>>(), n.max(0) as usize);
        for (r, dst) in rows.iter_mut().enumerate() {
            if *unknown {
                break;
            }
            dst.write(crate::f2::preagg::pdl::derived_run::sift_derived_predicate_pass(
                p,
                base,
                ptr::from_ref(rb).cast(),
                r as i32,
                unknown,
            ));
        }
        selected
    }
}
fn leaf_has_cd_patch(store: &CF2Store, gm: Option<&CColDeltaGranMap>, leaf: c_int) -> bool {
    let Some(gm) = gm else {
        return false;
    };
    unsafe {
        let store_ref = &*store;
        let gm = &*gm;
        let a0 = f2_delta_attnum(store, leaf);
        if a0 > 0 && (gm.attnum_bloom & cd_att_bit(a0)) != 0 {
            return true;
        }
        if !store_ref.spec.parent.is_null() {
            let par = *store_ref.spec.parent.add(leaf as usize);
            if par >= 0 {
                let ap = f2_delta_attnum(store, c_int::from(par));
                if ap > 0 && (gm.attnum_bloom & cd_att_bit(ap)) != 0 {
                    return true;
                }
            }
        }
        let attno = *store_ref.leaf_attno.add(leaf as usize) as usize;
        let first_leaf = *store_ref.att_first.add(attno);
        let af = f2_delta_attnum(store, first_leaf);
        af > 0 && (gm.attnum_bloom & cd_att_bit(af)) != 0
    }
}
fn try_passthrough_dcode(
    view: &CGranuleView,
    phys: c_int,
    dict: Option<&SiftDictEnc>,
    col: &mut CColIn,
    n: c_int,
) -> bool {
    unsafe {
        let Some(dict) = dict else {
            return false;
        };
        if phys < 0 || phys >= c_int::from((*(*view).hdr).nchunks) - 1 {
            return false;
        }
        let cref = &*(granule_hdr_chunk((*view).hdr, (phys + 1) as usize));
        if (cref.enc & SIFT_ENC_MASK) != SIFT_CENC_DICT_CODE || (cref.enc & SIFT_ENC_PART_DICT) == 0 {
            return false;
        }
        if sift_granule_chunk_len(view, phys) != n {
            return false;
        }
        let cap = n.max(1) as usize;
        let codes = host_alloc_array::<u32>(cap, false);
        let isnull = host_alloc_array::<bool>(cap, false);
        let mut gdict = <CGranuleDict as FromZeros>::new_zeroed();
        if !crate::host::sift_granule_str_codes(view, phys, codes, isnull, core::ptr::from_mut(&mut gdict).cast())
            || !gdict.part
            || gdict.n != dict.n
        {
            return false;
        }
        col.dcode = codes;
        col.isnull = isnull;
        col.s = ptr::null();
        col.slen = ptr::null();
        if (cref.flags & (SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_HAS_KINDS)) != 0 {
            let tags = callback_result(alloc_typed::<u8>(cap, false));
            let _ = sift_granule_tags(view, phys, tags);
            col.tag = tags;
        } else {
            col.tag = ptr::null();
        }
        true
    }
}
unsafe fn encode_dictionaries(
    input: &CPreaggPartInput,
    spec: *const CPreaggIndexSpec,
    view: &CGranuleView,
    dicts: *const *const SiftDictEnc,
    mut images: Option<&mut Images<'_>>,
    passthrough: *const bool,
    cols: *mut CColIn,
    nrows: c_int,
    selected: *const bool,
) -> Result<bool, SiftError> {
    unsafe {
        let input = &*input;
        let store = &*(*input.base).store;
        let ncols = store.ncols.max(0) as usize;
        let dictionaries = opt_slice(dicts, ncols);
        let passthrough = opt_slice(passthrough, ncols);
        for leaf in sift_pg_base::pg::ast::bms_iter((*spec).dict_leaves.cast()) {
            let ul = leaf as usize;
            let dict = dictionaries[ul];
            let pass = !passthrough.is_empty() && passthrough[ul];
            let col = cols.add(ul);
            let eoff = if (*col).group1 != 0 { (*cols.add(((*col).group1 - 1) as usize)).eoff } else { ptr::null() };
            let n = if !eoff.is_null() { (*eoff.add(nrows as usize) - *eoff) as i32 } else { nrows };
            if bms_is_member(leaf, input.local_dicts.cast()) {
                let schema_v = crate::f2::preagg::views::PreaggSchemaView::new(&*store.schema);
                let strip = !store.headerless && schema_v.col(ul).is_some_and(|c| c.r#type == SIFT_COLT_BYTEA);
                let len = n.max(0) as usize;
                let selected = if eoff.is_null() { sift_pg_base::guard::some_slice(selected, len) } else { None };
                let rows = StringRows::new(&*col, len, selected, strip);
                let codes = McxtRef::from_raw(ptr::null_mut()).alloc_zeroed_slice(rows.len())?;
                let is_encoded = match (images.as_deref_mut(), dict.as_ref()) {
                    (Some(images), _) => images.encode(ul, &rows, codes)?,
                    (None, Some(dict)) => {
                        let known = dict_enc_strings(dict);
                        rows.encode(codes, |string| dict_find_sorted(&known, string))
                    }
                    (None, None) => false,
                };
                if !is_encoded {
                    return Ok(false);
                }
                (*col).dcode = codes.as_ptr();
                continue;
            }
            let phys = if !input.remap.is_null() { c_int::from(*(*input.remap).phys.add(ul)) } else { leaf };
            if pass && try_passthrough_dcode(view, phys, dict.as_ref(), &mut *col, n) {
                continue;
            }
            if (dict).is_null() {
                return Ok(false);
            }
            let col_ref = &mut *col;
            if col_ref.s.is_null() && n > 0 && pass {
                let nu = n as usize;
                let sv = sift_pg_base::guard::opt_slice_mut(host_alloc_array::<CStrCell>(nu, true), nu);
                let sp = host_alloc_array::<*const c_char>(nu, false);
                let sl = host_alloc_array::<u32>(nu, false);
                let nv = host_alloc_array::<bool>(nu, false);
                col_ref.s = sp;
                col_ref.slen = sl;
                col_ref.isnull = nv;
                sift_pg_f2_storage::storage::granule::core::sift_rs_granule_strs_range(view, phys, 0, n, false, sv)?;
                let strings = sift_pg_base::guard::opt_slice_mut(sp.cast::<MaybeUninit<*const c_char>>(), nu);
                let lengths = sift_pg_base::guard::opt_slice_mut(sl.cast::<MaybeUninit<u32>>(), nu);
                let nulls = sift_pg_base::guard::opt_slice_mut(nv.cast::<MaybeUninit<bool>>(), nu);
                for (r, sc) in sv.iter().enumerate() {
                    strings[r].write(sc.p);
                    lengths[r].write(sc.len);
                    nulls[r].write(sc.isnull);
                }
            }
            #[cfg(feature = "testing")]
            {
                sift_preagg_refresh_stats.dict_reverse_lookups += 1;
            }
            let Some(codes) = crate::host::sift_hybrid_encode_col_dcodes(&*dict.cast(), col_ref, n as usize)? else {
                (*col).dcode = core::ptr::null();
                return Ok(false);
            };
            (*col).dcode = codes.into_raw().cast();
        }
        Ok(true)
    }
}
mod gran;
pub(super) use gran::*;
