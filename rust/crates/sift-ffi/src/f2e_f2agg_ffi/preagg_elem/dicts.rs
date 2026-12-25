use core::ffi::{c_int, c_void};

use crate::agg_exec_f2_ffi::{CSiftStrView, CSiftVec, SVEC_I32, SVEC_STRVIEW};
use crate::f2_part_l0_ffi::zone_verdict::{SiftColDef, SiftColPred};
use crate::f2e_f2agg_ffi::preagg_elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PDIM_DICT32, SIFT_PREAGG_MAX_DIMS,
    SIFT_PREAGG_MAX_DIST,
};
use crate::f2e_f2agg_ffi::preagg_scope::{CSiftKeyDict, CSiftPreaggGroupHdr};
use crate::flip5_agg_exec::CSiftGranuleDict;

use super::*;
use sift_abi::SiftErrBuf;

/// Returns whether element function `fn_id` is a map-each function (`sift_agg_preagg_fn_map`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_preagg_fn_map(fn_id: u32) -> bool {
    fn_id >= SAGG_E_EACH
}

/// Returns whether element function `fn_id` is supported by preagg cubes (`sift_agg_preagg_fn_ok`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_preagg_fn_ok(fn_id: u32) -> bool {
    sift_agg_preagg_fn_map(fn_id)
        || fn_id == SAGG_E_RECORDSET
        || fn_id == SAGG_E_ELEMS_TEXT
        || fn_id == SAGG_E_MEMBERS
}

#[inline]
fn find_leaf_in(leaves: &[u16], count: u8, leaf: c_int) -> c_int {
    let n = usize::from(count).min(leaves.len());
    for (i, &l) in leaves[..n].iter().enumerate() {
        if c_int::from(l) == leaf {
            return i as c_int;
        }
    }
    -1
}

/// Finds dimension index for `leaf` in `cd`, or `-1` (`sift_agg_preagg_find_dim`).
///
/// # Safety
/// `cd` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_find_dim(
    cd: *const CSiftPreaggCubeDesc,
    leaf: c_int,
) -> c_int {
    // SAFETY: `cd` is null or valid per caller contract.
    unsafe { cd.as_ref() }.map_or(-1, |cdr| find_leaf_in(&cdr.dim_leaf, cdr.ndims, leaf))
}

/// Finds measure index for `leaf` in `cd`, or `-1` (`sift_agg_preagg_find_meas`).
///
/// # Safety
/// `cd` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_find_meas(
    cd: *const CSiftPreaggCubeDesc,
    leaf: c_int,
) -> c_int {
    // SAFETY: `cd` is null or valid per caller contract.
    unsafe { cd.as_ref() }.map_or(-1, |cdr| find_leaf_in(&cdr.meas_leaf, cdr.nmeasures, leaf))
}

/// Finds distinct-set index for `leaf` in `cd`, or `-1` (`sift_agg_preagg_find_dist`).
///
/// # Safety
/// `cd` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_find_dist(
    cd: *const CSiftPreaggCubeDesc,
    leaf: c_int,
) -> c_int {
    // SAFETY: `cd` is null or valid per caller contract.
    unsafe { cd.as_ref() }.map_or(-1, |cdr| find_leaf_in(&cdr.dist_leaf, cdr.ndistinct, leaf))
}

unsafe fn make_key_dict(o: &CSiftF2GranOffer, pd: &CSiftPartDict) -> CSiftKeyDict {
    // SAFETY: non-throwing C accessor for `o.desc->part_gen`.
    let pgen = unsafe { crate::f2e_f2agg_ffi::desc_part_gen(o.desc.cast()) };
    // SAFETY: computes per-relation part dictionary generation.
    let gen_id = unsafe { sift_agg_dict_gen(o.rel, pgen) };
    CSiftKeyDict {
        d: CSiftGranuleDict {
            n: pd.n,
            off: pd.off,
            bytes: pd.bytes,
            part: true,
            gcx_gen: 0,
        },
        gen_id,
    }
}

unsafe fn make_list_dict(derived: *const c_void, leaf: u16) -> CSiftKeyDict {
    // SAFETY: `leaf >= SIFT_DERIVED_LEAF_BASE`.
    let pd = unsafe { sift_derived_list_dict(derived, c_int::from(leaf - SIFT_DERIVED_LEAF_BASE)) };
    if pd.is_null() {
        return CSiftKeyDict::zeroed();
    }
    // SAFETY: `pd` is non-null.
    let pdr = unsafe { &*pd };
    CSiftKeyDict {
        d: CSiftGranuleDict {
            n: pdr.n,
            off: pdr.off,
            bytes: pdr.bytes,
            part: true,
            gcx_gen: 0,
        },
        gen_id: 0,
    }
}

/// Rebinds derived-list dimension dictionaries in `dict[]` (`sift_agg_preagg_rebind_list_dicts`).
///
/// # Safety
/// `cd`, `dict` (`cd.ndims` entries), and `derived` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_rebind_list_dicts(
    cd: *const CSiftPreaggCubeDesc,
    dict: *mut CSiftKeyDict,
    derived: *const c_void,
) {
    if cd.is_null() || dict.is_null() {
        return;
    }
    // SAFETY: `cd` is non-null.
    let cdr = unsafe { &*cd };
    for d in 0..usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS) {
        if cdr.dim_leaf[d] >= SIFT_DERIVED_LEAF_BASE {
            // SAFETY: `d < cd.ndims` within `dict`.
            unsafe { *dict.add(d) = make_list_dict(derived, cdr.dim_leaf[d]) };
        }
    }
}

/// Loads part dictionaries for all string/image dimensions of `cd` (`sift_agg_preagg_dim_dicts`).
///
/// # Safety
/// `o`, `cd`, and `dict` (`cd.ndims` entries) must be valid; `derived` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_dim_dicts(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    dict: *mut CSiftKeyDict,
    derived: *const c_void,
) -> bool {
    if o.is_null() || cd.is_null() || dict.is_null() {
        return false;
    }
    // SAFETY: `o` and `cd` are non-null.
    let or = unsafe { &*o };
    // SAFETY: `cd` is non-null.
    let cdr = unsafe { &*cd };
    for d in 0..usize::from(cdr.ndims).min(SIFT_PREAGG_MAX_DIMS) {
        let kind = cdr.dim_kind[d];
        if !is_dict_dim(kind) {
            continue;
        }
        let leaf = cdr.dim_leaf[d];
        if !derived.is_null() && leaf >= SIFT_DERIVED_LEAF_BASE {
            // SAFETY: `d < cd.ndims` within `dict`.
            unsafe { *dict.add(d) = make_list_dict(derived, leaf) };
            continue;
        }
        // SAFETY: PG_TRY-guarded C hook loads part dictionary.
        let pd = unsafe {
            sift_f2e_pg_part_dict_load(
                or.rel,
                or.part,
                c_int::from(leaf),
                SIFT_DICT_KIND_STR,
                SiftErrBuf::uninit_header().as_mut_ptr(),
            )
        };
        if pd.is_null() && kind == SIFT_PDIM_DICT32 {
            return false;
        }
        let kd = if pd.is_null() {
            CSiftKeyDict::zeroed()
        } else {
            // SAFETY: `pd` is non-null.
            unsafe { make_key_dict(or, &*pd) }
        };
        // SAFETY: `d < cd.ndims` within `dict`.
        unsafe { *dict.add(d) = kd };
    }
    true
}

/// Loads part dictionary for a distinct-set leaf (`sift_agg_preagg_dist_dict`).
///
/// # Safety
/// `o` and `out` must be valid pointers.
pub(crate) unsafe fn sift_agg_preagg_dist_dict(
    o: *const CSiftF2GranOffer,
    leaf: c_int,
    kind: u32,
    out: *mut CSiftKeyDict,
) -> bool {
    let kind = kind as u8;
    if o.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: `o` is non-null.
    let or = unsafe { &*o };
    // SAFETY: PG_TRY-guarded C hook loads part dictionary.
    let pd = unsafe {
        sift_f2e_pg_part_dict_load(
            or.rel,
            or.part,
            leaf,
            SIFT_DICT_KIND_STR,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    };
    if kind != SIFT_PDIM_IMAGE32 && (kind == SIFT_PDIM_DICT32) != !pd.is_null() {
        return false;
    }
    if !pd.is_null() {
        // SAFETY: `pd` and `out` are non-null.
        unsafe { *out = make_key_dict(or, &*pd) };
    }
    true
}

/// Writes one cell's dictionary-coded string or scalar key into lane `n` of `v`
/// (`sift_agg_preagg_dict_str_vec`).
///
/// # Safety
/// `v` (with `v.data` covering lane `n`) and `dict` (when `v.type == SVEC_STRVIEW`) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_dict_str_vec(
    v: *mut CSiftVec,
    dict: *const CSiftKeyDict,
    code_key: i64,
    n: u32,
) {
    if v.is_null() {
        return;
    }
    // SAFETY: `v` is non-null.
    let vr = unsafe { &*v };
    let idx = n as usize;
    if vr.r#type == SVEC_STRVIEW {
        if dict.is_null() {
            return;
        }
        // SAFETY: `dict` is valid.
        let d = unsafe { &(*dict).d };
        if code_key < 0
            || (code_key as u64) >= u64::from(d.n)
            || d.off.is_null()
            || d.bytes.is_null()
        {
            return;
        }
        let code = code_key as usize;
        // SAFETY: `code + 1 <= d.n`.
        let start = unsafe { *d.off.add(code) };
        // SAFETY: `code + 1 <= d.n`.
        let end = unsafe { *d.off.add(code + 1) };
        // SAFETY: `d.bytes + start` is valid for `end - start` bytes.
        let sv = make_strview(unsafe { d.bytes.add(start as usize) }, end - start);
        // SAFETY: `idx` is within `vr.data`.
        unsafe { *vr.data.cast::<CSiftStrView>().add(idx) = sv };
    } else if vr.r#type == SVEC_I32 {
        // SAFETY: `idx` is within `vr.data`.
        unsafe { *vr.data.cast::<i32>().add(idx) = code_key as i32 };
    } else {
        // SAFETY: `idx` is within `vr.data`.
        unsafe { *vr.data.cast::<i64>().add(idx) = code_key };
    }
}

/// Validates that all distinct-set slots of `cells` are non-overflow and type-compatible
/// (`sift_agg_preagg_dist_cells_ok`).
///
/// # Safety
/// `cd`, `gran`, `dist`, and `dist_str` must be valid; `cells` and `bin_mask` may be null.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_preagg_dist_cells_ok(
    cd: *const CSiftPreaggCubeDesc,
    gran: *const CSiftPreaggGranPrefix,
    cells: *const u32,
    ncells: u32,
    naggs: c_int,
    dist: *const c_int,
    dist_str: *const bool,
    bin_mask: *const u8,
) -> bool {
    if cd.is_null() || gran.is_null() || naggs <= 0 {
        return true;
    }
    // SAFETY: `cd` and `gran` are non-null.
    let cdr = unsafe { &*cd };
    // SAFETY: `gran` is non-null.
    let gr = unsafe { &*gran };
    let n = if cells.is_null() { gr.ncells } else { ncells };
    if n == 0 {
        return true;
    }

    let nb = if cdr.bin_meas != 0 {
        SIFT_PAG_NBINS + 1
    } else {
        1
    };
    let csize = pag_cell_size(cdr) as usize;
    let base = gr.cells.cast::<u8>();

    let mut ud_s = [0i32; SIFT_PREAGG_MAX_DIST];
    let mut us_s = [false; SIFT_PREAGG_MAX_DIST];
    let mut ub_s = [0u8; SIFT_PREAGG_MAX_DIST];
    let mut nu = 0usize;

    for j in 0..naggs as usize {
        // SAFETY: `j < naggs`.
        let d = unsafe { *dist.add(j) };
        if d < 0 {
            continue;
        }
        // SAFETY: `j < naggs`.
        let is_str = unsafe { *dist_str.add(j) };
        let bm = if !bin_mask.is_null() && cdr.bin_meas != 0 {
            // SAFETY: `j < naggs`.
            unsafe { *bin_mask.add(j) }
        } else {
            0xff
        };
        let mut dup = false;
        for k in 0..nu {
            if ud_s[k] == d && us_s[k] == is_str {
                ub_s[k] |= bm;
                dup = true;
                break;
            }
        }
        if !dup && nu < SIFT_PREAGG_MAX_DIST {
            ud_s[nu] = d;
            us_s[nu] = is_str;
            ub_s[nu] = bm;
            nu += 1;
        }
    }
    if nu == 0 {
        return true;
    }

    let mut slot_off = [0usize; SIFT_PREAGG_MAX_DIST * (SIFT_PAG_NBINS + 1)];
    let mut slot_str = [false; SIFT_PREAGG_MAX_DIST * (SIFT_PAG_NBINS + 1)];
    let mut nslots = 0usize;
    for j in 0..nu {
        for b in 0..nb {
            if !bin_mask.is_null() && cdr.bin_meas != 0 && ((ub_s[j] >> b) & 1) == 0 {
                continue;
            }
            let dist_idx = if cdr.bin_meas != 0 {
                (ud_s[j] as u32) * ((SIFT_PAG_NBINS as u32) + 1) + (b as u32)
            } else {
                ud_s[j] as u32
            };
            slot_off[nslots] = pag_dist_offset(cdr, dist_idx) as usize;
            slot_str[nslots] = us_s[j];
            nslots += 1;
        }
    }
    if nslots == 0 {
        return true;
    }

    for i in 0..n as usize {
        let c = if cells.is_null() {
            i
        } else {
            // SAFETY: `i < n` within `cells`.
            unsafe { *cells.add(i) as usize }
        };
        // SAFETY: cell `c` lies within `gr.cells`.
        let cell_ptr = unsafe { base.add(c * csize) };
        // SAFETY: cell begins with `CSiftPreaggGroupHdr`.
        if unsafe { (*cell_ptr.cast::<CSiftPreaggGroupHdr>()).row_count } == 0 {
            continue;
        }
        for s in 0..nslots {
            // SAFETY: `slot_off[s]` points to a `CSiftPreaggDistRef` inside this cell.
            let r = unsafe { &*cell_ptr.add(slot_off[s]).cast::<CSiftPreaggDistRef>() };
            let mode = r.mode & SIFT_PDIST_MODE_MASK;
            if mode == SIFT_PDIST_EMPTY {
                continue;
            }
            let mode_ok = if slot_str[s] {
                mode == SIFT_PDIST_U32_LIST || mode == SIFT_PDIST_DICT_BM
            } else {
                pag_dist_integer(mode)
            };
            if mode == SIFT_PDIST_OVERFLOW || !mode_ok {
                return false;
            }
        }
    }
    true
}

unsafe fn is_nullflag_pred(
    o: &CSiftF2GranOffer,
    cd: &CSiftPreaggCubeDesc,
    nf_dim: usize,
    p: &SiftColPred,
) -> bool {
    if p.op != SIFT_COLOP_ISNULL && p.op != SIFT_COLOP_NOTNULL {
        return false;
    }
    // SAFETY: `p.col` indexes `o.schema.cols`.
    let d = unsafe { &*(*o.schema).cols.cast::<SiftColDef>().add(p.col as usize) };
    // SAFETY: `p.col` indexes `o.phys`.
    let phys = unsafe { o.offer_leaf(p.col) };
    d.lanes <= 1 && d.parent < 0 && d.lane == 0 && c_int::from(cd.dim_leaf[nf_dim]) == phys
}

/// Binds `IS NULL`/`IS NOT NULL` predicates matching a `SIFT_PDIM_NULLFLAG` dimension
/// (`sift_agg_preagg_bind_nullflag_preds`).
///
/// # Safety
/// `o`, `cd`, `preds`, `pb`, and `nf_covered` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_bind_nullflag_preds(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    preds: *const SiftColPred,
    npred: c_int,
    nf_dim: c_int,
    pb: *mut CSiftPreaggPredBind,
    nf_covered: *mut c_int,
) {
    // SAFETY: `nf_covered` is valid.
    unsafe { *nf_covered = 0 };
    if o.is_null() || cd.is_null() || pb.is_null() {
        return;
    }
    // SAFETY: `o`, `cd`, `pb` are non-null.
    let or = unsafe { &*o };
    // SAFETY: `cd` is non-null.
    let cdr = unsafe { &*cd };
    // SAFETY: `pb` is non-null.
    let pbr = unsafe { &mut *pb };
    pbr.nf_dim = nf_dim;
    pbr.nf_want = 2;

    for k in 0..npred.max(0) as usize {
        // SAFETY: `k < npred`.
        unsafe {
            *pbr.pred_nf_dim.add(k) = -1;
            *pbr.pred_nf_want.add(k) = 2;
        }
        if nf_dim >= 0 {
            // SAFETY: non-throwing bitmapset check.
            let imp = unsafe { sift_f2e_pg_bms_is_member(k as c_int, pbr.implied) };
            // SAFETY: `k < npred` within `preds`.
            let pk = unsafe { &*preds.add(k) };
            // SAFETY: `or`, `cdr`, `pk` are valid.
            if !imp && unsafe { is_nullflag_pred(or, cdr, nf_dim as usize, pk) } {
                let want = u8::from(pk.op == SIFT_COLOP_NOTNULL);
                // SAFETY: `k < npred`.
                unsafe {
                    *pbr.pred_nf_dim.add(k) = nf_dim;
                    *pbr.pred_nf_want.add(k) = want;
                }
                pbr.nf_want = if pbr.nf_want == 2 || pbr.nf_want == want {
                    want
                } else {
                    3
                };
                // SAFETY: `nf_covered` is valid.
                unsafe { *nf_covered += 1 };
            }
        }
    }
}
