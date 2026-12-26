//! Direct C-ABI exports replacing `src/col/f2/agg/map_preagg_kmap.c`,
//! backed by `#![forbid(unsafe_code)]` `sift_f2_agg::map_preagg::kmap`.

use core::ffi::{c_int, c_void};

use sift_f2_agg::key_buf::KeyPart;
use sift_f2_agg::map_preagg::kmap::{
    KmapInjectiveSet, StarChainDistinct, canonical_f64_distinct_bits, kdim_attr_type_ok,
    star_hash_bytes64, star_mix64,
};
use sift_vec::VEC_LEN;

use crate::agg_exec_f2_ffi::expr_str::{CSiftAggCol, CSiftAggDerive};
use crate::agg_exec_f2_ffi::{CSiftStrView, CSiftVec};
use crate::agg2_planner_ffi::star_abi::{
    CSiftStarDim, SIFT_STAR_MAX_PAY, SSC_F64, SSC_INT, SSC_STR,
};
use crate::f2e_f2agg_ffi::map_abi::{CMapPreagg, SIFT_AGG_MAX_KEYS};
use crate::f2e_f2agg_ffi::map_dim_ffi::sift_agg_map_dim_ldim_first;
use crate::f2e_f2agg_ffi::preagg_elem::range::sift_agg_preagg_cell_range_matches;
use crate::f2e_f2agg_ffi::preagg_elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PDIM_DICT32,
};
use crate::f2e_f2agg_ffi::preagg_live_ffi::CLiveGran;
use crate::f2e_f2agg_ffi::preagg_scope::CSiftPreaggGroupHdr;
use crate::flip5_agg_exec::CSiftGranuleDict;
use crate::guard::opt_slice;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_aex_ffi::agg_tail_ffi::sift_agg_ldim_keys_unique;
use crate::r3_f2as_ffi::{err_failed, finish_out};
use sift_abi::agg::{SVEC_BOOL, SVEC_DATUM, SVEC_I32, SVEC_STRVIEW};
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::agg::consts::MJ_SRC_ELEM0;
use crate::f2::agg::consts::MJ_SRC_KDIM;
use crate::f2::agg::consts::SAGG_SRC_DIM;
use crate::f2::agg::consts::SAGG_SRC_ELEM;
use crate::f2::agg::consts::SIFT_AGG_JOINED_DIM;
use crate::f2::agg::consts::SIFT_AGG_MAX_COLS;
use crate::f2::agg::consts::SVD_PG_EXPR;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CSiftAggPgItem {
    pub(crate) expr: *mut c_void,
    pub(crate) restype: u32,
    pub(crate) nin: c_int,
    pub(crate) col: [CSiftAggCol; SIFT_AGG_MAX_COLS],
}

#[inline]
pub(crate) unsafe fn sift_agg_pgexpr_item(
    s: *const CSiftAggSpec,
    d: *const CSiftAggDerive,
    out: *mut CSiftAggPgItem,
) {
    // SAFETY: forwards to `s1_exports::sift_agg_pgexpr_item`.
    unsafe { crate::r3_apv_ffi::s1_exports::sift_agg_pgexpr_item(s.cast(), d.cast(), out.cast()) };
}

#[inline]
unsafe fn sift_agg_key_generic(spec: *const CSiftAggSpec, c: *const CSiftAggCol) -> bool {
    unsafe { crate::r3_apv_ffi::core_a::datum::sift_agg_key_generic(spec.cast(), c.cast()) }
}

#[inline]
unsafe fn sift_granule_dict_code(v: i64, d: *const CSiftGranuleDict) -> u32 {
    unsafe { crate::r3_col_ffi::gran_tramps_b::sift_granule_dict_code(v, d.cast()) }
}

#[inline]
const fn pag_bins_size(cd: &CSiftPreaggCubeDesc) -> usize {
    if cd.bin_meas != 0 { 24 } else { 0 }
}

#[inline]
const fn pag_enum_size(cd: &CSiftPreaggCubeDesc) -> usize {
    let a = if (cd.flags & (1 << 4)) != 0 { 48 } else { 0 };
    let b = if (cd.flags & (1 << 5)) != 0 { 16 } else { 0 };
    a + b
}

#[inline]
const fn pag_fact_size(cd: &CSiftPreaggCubeDesc) -> usize {
    if (cd.flags & (1 << 3)) != 0 {
        8 + (cd.nmeasures as usize) * 48 + pag_bins_size(cd) + pag_enum_size(cd)
    } else {
        0
    }
}

#[inline]
const fn pag_cell_ndist(cd: &CSiftPreaggCubeDesc) -> usize {
    (cd.ndistinct as usize) * if cd.bin_meas != 0 { 6 } else { 1 }
}

#[inline]
const fn pag_cell_size(cd: &CSiftPreaggCubeDesc) -> usize {
    144 + (cd.nmeasures as usize) * 48
        + pag_bins_size(cd)
        + pag_fact_size(cd)
        + pag_cell_ndist(cd) * 8
        + (cd.nsketches as usize) * 8
}

#[inline]
unsafe fn star_pay_null(d: &CSiftStarDim, pay: usize, i: usize) -> bool {
    // SAFETY: `d` arrays are initialized for `i < d.nrows`.
    unsafe {
        if d.dense {
            ((*d.dnull[pay].add(i >> 6) >> (i & 63)) & 1) != 0
        } else {
            *d.null[d.shape.nkeys as usize + pay].add(i) != 0
        }
    }
}

#[inline]
unsafe fn star_pay_bits(d: &CSiftStarDim, pay: usize, i: usize) -> u64 {
    // SAFETY: `d` arrays are initialized for `i < d.nrows`.
    unsafe {
        if d.dense {
            let width = if d.shape.pcls[pay] == SSC_INT && d.shape.pwidth[pay] != 0 {
                d.shape.pwidth[pay]
            } else {
                8
            };
            match width {
                1 => i64::from(*d.dpay[pay].cast::<i8>().add(i)) as u64,
                2 => i64::from(*d.dpay[pay].cast::<i16>().add(i)) as u64,
                4 => i64::from(*d.dpay[pay].cast::<i32>().add(i)) as u64,
                _ => *d.dpay[pay].cast::<u64>().add(i),
            }
        } else {
            *d.col[d.shape.nkeys as usize + pay].add(i)
        }
    }
}

#[inline]
unsafe fn star_pay_len(d: &CSiftStarDim, pay: usize, i: usize) -> u32 {
    // SAFETY: `d` arrays are initialized for `i < d.nrows`.
    unsafe {
        if d.dense {
            *d.dlen[pay].add(i)
        } else {
            *d.len[d.shape.nkeys as usize + pay].add(i)
        }
    }
}

#[inline]
unsafe fn star_row_null_key(d: &CSiftStarDim, i: usize) -> bool {
    if d.dense {
        return false;
    }
    let nk = d.shape.nkeys.max(0) as usize;
    for k in 0..nk {
        // SAFETY: `d.null[k]` covers `d.nrows`.
        if ((d.shape.null_safe >> k) & 1) == 0 && unsafe { *d.null[k].add(i) != 0 } {
            return true;
        }
    }
    false
}

#[inline]
unsafe fn star_rows_equal(d: &CSiftStarDim, a: usize, b: usize) -> bool {
    let nk = d.shape.nkeys.max(0) as usize;
    for k in 0..nk {
        // SAFETY: `d.null[k]`, `d.col[k]`, `d.len[k]`, `d.arena` cover rows `a`, `b`.
        unsafe {
            let na = *d.null[k].add(a) != 0;
            let nb = *d.null[k].add(b) != 0;
            if na || nb {
                if na != nb {
                    return false;
                }
                continue;
            }
            if d.shape.kcls[k] == SSC_STR {
                let la = *d.len[k].add(a) as usize;
                let lb = *d.len[k].add(b) as usize;
                if la != lb {
                    return false;
                }
                if la > 0 {
                    let sa = core::slice::from_raw_parts(
                        d.arena.cast::<u8>().add(*d.col[k].add(a) as usize),
                        la,
                    );
                    let sb = core::slice::from_raw_parts(
                        d.arena.cast::<u8>().add(*d.col[k].add(b) as usize),
                        lb,
                    );
                    if sa != sb {
                        return false;
                    }
                }
            } else if *d.col[k].add(a) != *d.col[k].add(b) {
                return false;
            }
        }
    }
    true
}

unsafe fn chain_distinct_ok(d: &CSiftStarDim, pay: &[usize], head: u32, len: u32) -> bool {
    let mut set = StarChainDistinct::with_capacity(len as usize);
    let mut parts: [KeyPart<'_>; SIFT_STAR_MAX_PAY] = [KeyPart::Null; SIFT_STAR_MAX_PAY];
    let mut r = head;
    while r != 0 {
        let ri = (r - 1) as usize;
        for (k, &p) in pay.iter().enumerate() {
            // SAFETY: `ri < d.nrows` and `p < SIFT_STAR_MAX_PAY`.
            parts[k] = unsafe {
                if star_pay_null(d, p, ri) {
                    KeyPart::Null
                } else if d.shape.pcls[p] == SSC_STR {
                    let off = star_pay_bits(d, p, ri) as usize;
                    let slen = star_pay_len(d, p, ri) as usize;
                    let bytes = if slen == 0 {
                        &[]
                    } else {
                        core::slice::from_raw_parts(d.arena.cast::<u8>().add(off), slen)
                    };
                    KeyPart::Bytes(bytes)
                } else if d.shape.pcls[p] == SSC_F64 {
                    KeyPart::Word(canonical_f64_distinct_bits(star_pay_bits(d, p, ri)))
                } else {
                    KeyPart::Word(star_pay_bits(d, p, ri))
                }
            };
        }
        if !set.insert_unique(parts[..pay.len()].iter().copied()) {
            return false;
        }
        // SAFETY: `d.next` covers `d.nrows`.
        r = unsafe { *d.next.add(ri) };
    }
    true
}

pub(crate) fn kdim_attr_type_ok_rs(base_typid: u32) -> bool {
    kdim_attr_type_ok(base_typid)
}

/// Pure Rust equivalent of `sift_agg_map_ldim_distinct_ok`.
///
/// # Safety
/// `m` must point to a valid `SiftAggMapPreagg`.
pub(crate) unsafe fn sift_agg_map_ldim_distinct_ok(m: *const CMapPreagg) -> bool {
    if m.is_null() {
        return false;
    }
    // SAFETY: `m`, `m.spec`, `m.u`, `m.u.pipe`, and `dim` are valid.
    unsafe {
        let mr = &*m;
        let spec = &*mr.spec;
        let dc = &mr.dim_ctx;
        let dim = &*(*(*mr.u).pipe).dim[dc.ldim as usize].cast::<CSiftStarDim>();
        if !mr.has_count_rows || sift_agg_ldim_keys_unique(dim) {
            return true;
        }
        if dc.njexpr > 0 || dc.nresid > 0 {
            return false;
        }
        let mut common_mask = !0u32;
        let set_masks = opt_slice(spec.set_mask, spec.nsets.max(0) as usize);
        for &sm in set_masks {
            common_mask &= sm;
        }
        let mut pay = [0usize; SIFT_STAR_MAX_PAY];
        let mut np = 0usize;
        let keys = opt_slice(spec.key, spec.nkeys.max(0) as usize);
        for (i, k) in keys.iter().enumerate() {
            if spec.nsets > 0 && ((common_mask >> i) & 1) == 0 {
                continue;
            }
            if k.derive != 0 || k.src != SAGG_SRC_DIM || k.dim != dc.ldim {
                continue;
            }
            if sift_agg_key_generic(mr.spec, k) {
                return false;
            }
            let slot = k.slot as usize;
            if !pay[..np].contains(&slot) {
                if np >= SIFT_STAR_MAX_PAY {
                    return false;
                }
                pay[np] = slot;
                np += 1;
            }
        }
        if np == 0 {
            return false;
        }
        let head = opt_slice(dim.head, dim.ht_cap as usize);
        for &h in head {
            if h == 0 || *dim.next.add((h - 1) as usize) == 0 {
                continue;
            }
            let mut len = 0u32;
            let mut r = h;
            while r != 0 {
                len += 1;
                r = *dim.next.add((r - 1) as usize);
            }
            if !chain_distinct_ok(dim, &pay[..np], h, len) {
                return false;
            }
        }
        true
    }
}

/// Direct C-ABI export of `sift_agg_kmap_dim_keys_unique`.
///
/// # Safety
/// `dim` must point to a valid `SiftStarDim`.
pub(crate) unsafe fn sift_agg_kmap_dim_keys_unique(dim: *const CSiftStarDim) -> bool {
    if dim.is_null() {
        return true;
    }
    // SAFETY: `dim` is a valid `SiftStarDim`.
    unsafe {
        let d = &*dim;
        if d.unique_keys {
            return true;
        }
        let head = opt_slice(d.head, d.ht_cap as usize);
        for &h in head {
            if h == 0 || *d.next.add((h - 1) as usize) == 0 {
                continue;
            }
            let mut ra = h;
            while ra != 0 {
                let a = (ra - 1) as usize;
                if !star_row_null_key(d, a) {
                    let mut rb = *d.next.add(a);
                    while rb != 0 {
                        let b = (rb - 1) as usize;
                        if !star_row_null_key(d, b) && star_rows_equal(d, a, b) {
                            return false;
                        }
                        rb = *d.next.add(b);
                    }
                }
                ra = *d.next.add(a);
            }
        }
        true
    }
}

#[inline]
unsafe fn star_dim_str_eq(dim: &CSiftStarDim, c: usize, r0: usize, want: &[u8]) -> bool {
    // SAFETY: `dim.len[c]`, `dim.col[c]`, and `dim.arena` cover row `r0`.
    unsafe {
        let dl = *dim.len[c].add(r0) as usize;
        dl == want.len()
            && (dl == 0
                || core::slice::from_raw_parts(
                    dim.arena.cast::<u8>().add(*dim.col[c].add(r0) as usize),
                    dl,
                ) == want)
    }
}

/// Direct C-ABI export of `sift_agg_map_dim_kdim_first`.
///
/// # Safety
/// `m` and `grp` must be valid pointers.
pub(crate) unsafe fn sift_agg_map_dim_kdim_first(
    m: *const CMapPreagg,
    grp: *const CSiftPreaggGroupHdr,
) -> u32 {
    if m.is_null() || grp.is_null() {
        return 0;
    }
    // SAFETY: `m`, `grp`, `dim`, and `pb.dict` are valid.
    unsafe {
        let mr = &*m;
        let grp = &*grp;
        let dc = &mr.dim_ctx;
        let pb = &mr.pb;
        let dim = &*(*(*mr.u).pipe).dim[dc.kdim as usize].cast::<CSiftStarDim>();
        let kd = pb.key_dim;
        if dim.nrows == 0 || kd < 0 || ((grp.dim_null_mask >> (kd as u32)) & 1) != 0 {
            return 0;
        }
        let dict = &pb.dict[kd as usize].d;
        let code = sift_granule_dict_code(grp.keys[kd as usize], dict) as usize;
        let eoff0 = *dict.off.add(code) as usize;
        let eoff1 = *dict.off.add(code + 1) as usize;
        let elen = (eoff1 - eoff0) as u32;
        let ep = if elen == 0 {
            &[]
        } else {
            core::slice::from_raw_parts(dict.bytes.cast::<u8>().add(eoff0), elen as usize)
        };

        let mut attr_str = false;
        let mut attr_i = 0i64;
        let mut ap: &[u8] = &[];
        if dc.kdim_attr_key >= 0 {
            let kr = dc.kdim_req as usize;
            let rb = &pb.db.req[kr];
            attr_str = dc.req[kr].is_str;
            if rb.dim < 0 {
                if mr.req_const_null[kr] {
                    return 0;
                }
                attr_i = mr.req_const_val[kr];
            } else {
                let rd = rb.dim as usize;
                if ((grp.dim_null_mask >> (rd as u32)) & 1) != 0 {
                    return 0;
                }
                if attr_str {
                    let adict = &pb.dict[rd].d;
                    let acode = sift_granule_dict_code(grp.keys[rd], adict) as usize;
                    let aoff0 = *adict.off.add(acode) as usize;
                    let aoff1 = *adict.off.add(acode + 1) as usize;
                    let alen = aoff1 - aoff0;
                    ap = if alen == 0 {
                        &[]
                    } else {
                        core::slice::from_raw_parts(adict.bytes.cast::<u8>().add(aoff0), alen)
                    };
                } else {
                    attr_i = grp.keys[rd];
                }
            }
        }
        let mut h = 0u64;
        let nk = dim.shape.nkeys.max(0) as usize;
        for c in 0..nk {
            let kh = if c as c_int == dc.kdim_elem_key {
                star_hash_bytes64(ep)
            } else if attr_str {
                star_hash_bytes64(ap)
            } else {
                star_mix64(attr_i as u64)
            };
            h = star_mix64(h.wrapping_mul(31).wrapping_add(kh));
        }
        let mask = dim.ht_cap - 1;
        let mut slot = (h as u32) & mask;
        while *dim.head.add(slot as usize) != 0 {
            let head_row = *dim.head.add(slot as usize);
            let r0 = (head_row - 1) as usize;
            let mut matched = true;
            for c in 0..nk {
                if *dim.null[c].add(r0) != 0 {
                    matched = false;
                    break;
                }
                if c as c_int == dc.kdim_elem_key {
                    if !star_dim_str_eq(dim, c, r0, ep) {
                        matched = false;
                        break;
                    }
                } else if attr_str {
                    if !star_dim_str_eq(dim, c, r0, ap) {
                        matched = false;
                        break;
                    }
                } else if *dim.col[c].add(r0) != attr_i as u64 {
                    matched = false;
                    break;
                }
            }
            if matched {
                return head_row;
            }
            slot = (slot + 1) & mask;
        }
        0
    }
}

/// Direct C-ABI export of `sift_agg_map_dim_kdim_next`.
///
/// # Safety
/// `m` must point to a valid `SiftAggMapPreagg`.
pub(crate) unsafe fn sift_agg_map_dim_kdim_next(m: *const CMapPreagg, dr: u32) -> u32 {
    if m.is_null() || dr == 0 {
        return 0;
    }
    // SAFETY: `m`, `m.u.pipe.dim[kdim]`, and `dim.next` are valid.
    unsafe {
        let mr = &*m;
        let dim = &*(*(*mr.u).pipe).dim[mr.dim_ctx.kdim as usize].cast::<CSiftStarDim>();
        *dim.next.add((dr - 1) as usize)
    }
}

unsafe fn kmap_col_depends(mr: &CMapPreagg, c: &CSiftAggCol) -> bool {
    // SAFETY: `mr.spec` is valid.
    let spec = unsafe { &*mr.spec };
    let dc = &mr.dim_ctx;
    if c.derive > 0 {
        let d = &spec.derive[(c.derive - 1) as usize];
        if d.kind != SVD_PG_EXPR {
            for i in 0..(d.ncond.max(0) as usize) {
                // SAFETY: recursive call on valid `mr`.
                if unsafe { kmap_col_depends(mr, &d.cond[i]) } {
                    return true;
                }
            }
            // SAFETY: recursive call on valid `mr`.
            return unsafe { kmap_col_depends(mr, &d.src) };
        }
        // SAFETY: POD zero-init filled by `sift_agg_pgexpr_item`.
        let mut it: CSiftAggPgItem = unsafe { core::mem::zeroed() };
        // SAFETY: `mr.spec` and `d` are valid.
        unsafe { sift_agg_pgexpr_item(mr.spec, d, &mut it) };
        for i in 0..(it.nin.max(0) as usize).min(SIFT_AGG_MAX_COLS) {
            // SAFETY: recursive call on valid `mr`.
            if unsafe { kmap_col_depends(mr, &it.col[i]) } {
                return true;
            }
        }
        return false;
    }
    if c.src == SAGG_SRC_ELEM && c.slot == 0 {
        return true;
    }
    if dc.kdim >= 0 && c.src == SAGG_SRC_DIM && c.dim == dc.kdim {
        return true;
    }
    if c.src == SAGG_SRC_DIM && c.dim == SIFT_AGG_JOINED_DIM {
        for j in 0..(dc.njexpr.max(0) as usize) {
            let je = &dc.jexpr[j];
            if je.is_jexpr && je.idx == c.slot {
                for i in 0..(je.nin.max(0) as usize) {
                    if je.src_kind[i] == MJ_SRC_KDIM || je.src_kind[i] == MJ_SRC_ELEM0 {
                        return true;
                    }
                }
                return false;
            }
        }
    }
    false
}

unsafe fn collect_kmap_keys(
    mr: &CMapPreagg,
    kidx: &mut [usize; SIFT_AGG_MAX_KEYS],
) -> Option<usize> {
    // SAFETY: `mr.spec` is valid.
    unsafe {
        let spec = &*mr.spec;
        let mut common_mask = !0u32;
        for &sm in opt_slice(spec.set_mask, spec.nsets.max(0) as usize) {
            common_mask &= sm;
        }
        let mut nk = 0usize;
        let keys = opt_slice(spec.key, spec.nkeys.max(0) as usize);
        for (i, k) in keys.iter().enumerate() {
            if spec.nsets > 0 && ((common_mask >> i) & 1) == 0 {
                continue;
            }
            if kmap_col_depends(mr, k) {
                if sift_agg_key_generic(mr.spec, k) {
                    return None;
                }
                kidx[nk] = i;
                nk += 1;
            }
        }
        Some(nk)
    }
}

/// Direct C-ABI export of `sift_agg_map_dim_kmap_keys_ok`.
///
/// # Safety
/// `m` must point to a valid `SiftAggMapPreagg`.
pub(crate) unsafe fn sift_agg_map_dim_kmap_keys_ok(m: *const CMapPreagg) -> bool {
    if m.is_null() {
        return false;
    }
    let mut kidx = [0usize; SIFT_AGG_MAX_KEYS];
    // SAFETY: `m` is valid.
    unsafe { collect_kmap_keys(&*m, &mut kidx).is_some() }
}

#[inline]
unsafe fn strview_bytes(s: &CSiftStrView) -> &[u8] {
    let len = s.len as usize;
    if len == 0 {
        &[]
    } else if len <= 12 {
        // SAFETY: inline string bytes occupy 12 bytes starting at `s.prefix`.
        unsafe { core::slice::from_raw_parts(s.prefix.as_ptr(), len) }
    } else {
        // SAFETY: out-of-line string pointer `s.u.ptr` covers `len` bytes.
        unsafe { core::slice::from_raw_parts(s.u.ptr.cast::<u8>(), len) }
    }
}

unsafe fn inj_check_cell(
    inj: &mut KmapInjectiveSet,
    mr: &CMapPreagg,
    cd: &CSiftPreaggCubeDesc,
    grp: &CSiftPreaggGroupHdr,
    key_dim: usize,
    kidx: &[usize],
    r: usize,
) -> bool {
    let mut parts: [KeyPart<'_>; SIFT_AGG_MAX_KEYS] = [KeyPart::Null; SIFT_AGG_MAX_KEYS];
    for (i, &ki) in kidx.iter().enumerate() {
        // SAFETY: `mr.keyvec[ki]` is a valid `CSiftVec` covering row `r`.
        parts[i] = unsafe {
            let v: &CSiftVec = &*(*mr.keyvec.add(ki));
            let ok = v.all_valid || ((*v.valid.add(r >> 6) >> (r & 63)) & 1) != 0;
            if !ok {
                KeyPart::Null
            } else if v.r#type == SVEC_STRVIEW {
                let sv = &*v.data.cast::<CSiftStrView>().add(r);
                KeyPart::Bytes(strview_bytes(sv))
            } else if v.r#type == SVEC_I32 {
                KeyPart::Word(i64::from(*v.data.cast::<i32>().add(r)) as u64)
            } else if v.r#type == SVEC_BOOL {
                KeyPart::Word(u64::from(*v.data.cast::<u8>().add(r) != 0))
            } else {
                KeyPart::Word(*v.data.cast::<u64>().add(r))
            }
        };
    }
    let ndims = (cd.ndims as usize).min(grp.keys.len());
    inj.check_insert(
        grp.dim_null_mask,
        &grp.keys[..ndims],
        key_dim,
        parts[..kidx.len()].iter().copied(),
        grp.keys[key_dim],
    )
}

/// Rust implementation of `sift_agg_map_dim_kmap_gran_injective` with PG-safe
/// callback trampolines (`*err` carries any caught PG error).
///
/// # Safety
/// Pointers must be valid; `err` must point to a writable `SiftErrBuf`.
pub(crate) unsafe fn map_dim_kmap_gran_injective_rs(
    m: *mut CMapPreagg,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    gran: *const CLiveGran,
    nmatch: u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: bool = (|| -> bool {
        if m.is_null() || o.is_null() || cd.is_null() || gran.is_null() {
            return false;
        }
        // SAFETY: pointers checked non-null and valid for the duration of the call.
        unsafe {
            let mr = &mut *m;
            let cdr = &*cd;
            let gr = &*gran;
            let key_dim = mr.pb.key_dim;
            let mut kidx = [0usize; SIFT_AGG_MAX_KEYS];
            if key_dim < 0 || cdr.dim_kind[key_dim as usize] != SIFT_PDIM_DICT32 {
                return false;
            }
            let Some(nk) = collect_kmap_keys(mr, &mut kidx) else {
                return false;
            };
            let mut inj = KmapInjectiveSet::with_capacity(gr.ncells as usize);
            let mut cell_idx = [0u32; VEC_LEN];
            let mut n = 0u32;
            let mut ok = true;
            let stride = pag_cell_size(cdr);

            mr.has_period_row = false;
            if mr.range_dim >= 0 && !mr.match_rows.is_null() && nmatch > 0 {
                mr.period_row = *mr.match_rows;
            }
            crate::f2e_f2agg_ffi::map_fold_ffi::batch_reset_impl(m);
            for c in 0..=gr.ncells {
                if !ok {
                    break;
                }
                if c < gr.ncells {
                    let grp = gr
                        .cells
                        .add((c as usize) * stride)
                        .cast::<CSiftPreaggGroupHdr>();
                    let grpr = &*grp;
                    let mut cmatch = 1u32;
                    if grpr.row_count == 0 {
                        continue;
                    }
                    let passes =
                        crate::f2e_f2agg_ffi::map_fold_ffi::sift_agg_map_cell_passes(m, o, cd, grp);
                    if !passes {
                        continue;
                    }
                    if mr.use_month_cells {
                        let rmd = mr.pb.eb.range_month_dim;
                        if ((grpr.dim_null_mask >> (rmd as u32)) & 1) != 0
                            || !sift_agg_preagg_cell_range_matches(
                                (*(*mr.u).pipe).dim[mr.range_dim as usize],
                                cd,
                                grp,
                                rmd,
                                mr.has_count_rows,
                                mr.dist_rpay.as_ptr(),
                                (*mr.spec).nkeys,
                                mr.match_rows,
                                &mut cmatch,
                            )
                            || cmatch == 0
                        {
                            continue;
                        }
                        mr.period_row = *mr.match_rows;
                    }
                    if mr.dim_ctx.ldim >= 0 {
                        let lr = sift_agg_map_dim_ldim_first(m, grp);
                        if lr == 0 {
                            continue;
                        }
                        mr.dim_ctx.ldim_row = lr;
                    }
                    mr.dim_ctx.kdim_row = sift_agg_map_dim_kdim_first(m, grp);
                    cell_idx[n as usize] = c;
                    crate::f2e_f2agg_ffi::map_cell_dims_rs(m, grp, n, err);
                    if err_failed(err) {
                        return false;
                    }
                    n += 1;
                    if (n as usize) < VEC_LEN {
                        continue;
                    }
                }
                if n > 0 {
                    let bs = (*mr.u).em.obs;
                    crate::f2e_f2agg_ffi::map_fold_ffi::prep_batch_rs(m, n, true, err);
                    if err_failed(err) {
                        return false;
                    }
                    for &ki in &kidx[..nk] {
                        if (*(*mr.keyvec.add(ki))).r#type == SVEC_DATUM {
                            ok = false;
                            break;
                        }
                    }
                    let nwords = (n as usize).div_ceil(64);
                    for w in 0..nwords {
                        if !ok {
                            break;
                        }
                        let mut bits = (*bs).mask[w];
                        while ok && bits != 0 {
                            let r = w * 64 + (bits.trailing_zeros() as usize);
                            bits &= bits - 1;
                            let ci = cell_idx[r] as usize;
                            let grp = &*gr.cells.add(ci * stride).cast::<CSiftPreaggGroupHdr>();
                            if !inj_check_cell(
                                &mut inj,
                                mr,
                                cdr,
                                grp,
                                key_dim as usize,
                                &kidx[..nk],
                                r,
                            ) {
                                ok = false;
                            }
                        }
                    }
                    crate::f2e_f2agg_ffi::map_fold_ffi::batch_reset_impl(m);
                    n = 0;
                }
            }
            ok
        }
    })();
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}
