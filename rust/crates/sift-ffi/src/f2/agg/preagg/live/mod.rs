//! Complete Rust cutover for `src/col/f2/agg/preagg_live.c`
//! backed by `#![forbid(unsafe_code)]` `sift_f2_agg::preagg::{live_engine, plan_live}`.

pub(crate) use crate::r3_f2_fm_ffi::col_delta_overlay::CSiftColDeltaPatchIter;
pub(crate) use crate::r3_f2_fm_ffi::col_delta_overlay::iter::{
    sift_col_delta_find_row, sift_col_delta_patches_all,
};

/// Inline Rust equivalent of `sift_col_delta_patch_next` (`col_delta.h`).
#[inline]
pub(crate) unsafe fn sift_col_delta_patch_next(
    it: &mut CSiftColDeltaPatchIter,
) -> *const CLivePatch {
    // SAFETY: `it.at[0..it.n]` and `it.end[0..it.n]` are initialized by `sift_col_delta_patches_all`.
    unsafe {
        let n = it.n.max(0) as usize;
        if n == 1 {
            if it.at[0] == it.end[0] {
                return ptr::null();
            }
            let p = it.at[0];
            it.at[0] = p.add(1);
            return p.cast();
        }
        let cmp_cell = |a: *const CLivePatch, b: *const CLivePatch| -> core::cmp::Ordering {
            let (ar, br) = (&*a, &*b);
            ar.attnum
                .cmp(&br.attnum)
                .then_with(|| ar.row_ordinal.cmp(&br.row_ordinal))
        };
        let mut best: *const CLivePatch = ptr::null();
        for i in 0..n {
            if it.at[i] != it.end[i] {
                let cur = it.at[i].cast::<CLivePatch>();
                if best.is_null() || cmp_cell(cur, best).is_lt() {
                    best = cur;
                }
            }
        }
        if !best.is_null() {
            for i in 0..n {
                if it.at[i] != it.end[i] && cmp_cell(it.at[i].cast(), best).is_eq() {
                    it.at[i] = it.at[i].add(1);
                }
            }
        }
        best
    }
}
pub(crate) mod elem;
mod pred_rows;
pub(crate) use pred_rows::agg_preagg_live_inner;
use pred_rows::live_filter_pred_dead;

pub use elem::sift_preagg_elem_live_subtract;

use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;

use sift_f2_agg::preagg::live_engine::{
    LivePatchVal, SIFT_CDCOL_IS_NULL, SIFT_CDCOL_KIND_MASK, SIFT_CELL_F8, SIFT_CELL_INT,
    SIFT_CELL_STR, SIFT_PDIM_DICT32, live_dim_transform, patch_vals_equal,
};

use crate::agg_exec_f2_ffi::f2_proj::CSiftCell;
use crate::f2c_preagg_derived_ffi::delta_rows_api::sift_preagg_pending_mask;
use crate::f2c_preagg_derived_ffi::preagg_delta_ffi::sift_rs_preagg_v2_subtract_cols;
use crate::f2d_storage_ffi::granule_codes_ffi::sift_rs_granule_point_strs;
use crate::f2d_storage_ffi::granule_core_ffi::{
    sift_rs_granule_point_f8, sift_rs_granule_point_ints,
};
use crate::f2e_f2agg_ffi::abi_readers::part_hdr_dims;
use crate::f2e_f2agg_ffi::preagg_core_ffi::abi::CSiftF2StoreView;
use crate::f2e_f2agg_ffi::preagg_core_ffi::host::{
    has_err, pg_alloc_cur, pg_bms_next, sift_f2e_pg_bms_is_member, sift_pg_pp_call_c,
    sift_pg_pp_note_stat,
};
use crate::f2e_f2agg_ffi::preagg_elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, SIFT_PREAGG_MAX_DIMS,
};
use crate::f2e_f2agg_ffi::preagg_scope::CSiftKeyDict;
use crate::guard::opt_slice;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_f2_gp_ffi::delvec_ffi::dv_exports::sift_r3_dv_mask64;
use sift_abi::SiftErrBuf;
pub(crate) use sift_abi::format::SIFT_DV_MASK_WORDS;

pub(crate) use crate::f2::agg::consts::SIFT_PAG_NBINS;
pub(crate) use crate::f2::agg::consts::SIFT_PMEAS_F8;
pub(crate) use crate::f2::agg::consts::SIFT_PMEAS_INT64;
pub(crate) use crate::f2::agg::consts::SIFT_PMEAS_NUM64;
pub(crate) use crate::f2::agg::consts::SIFT_PREAGG_DEAD_MAX;
pub(crate) use crate::f2::storage::abi::consts::SIFT_PMEAS_F4;
pub(crate) const SIFT_PM_IS_NUM64: u32 = 32;
pub(crate) use crate::f2::agg::consts::ASRC_DIST;
pub(crate) use crate::f2::agg::consts::ASRC_HLL;
pub(crate) use crate::f2::agg::consts::FIRST_LOW_INVALID_HEAP_ATT;
pub(crate) use crate::f2::agg::consts::SIFT_CD_ATT_TID_REMAP;
pub(crate) use crate::f2::agg::consts::SIFT_DERIVED_LEAF_BASE;
pub(crate) use crate::f2::agg::consts::SIFT_PDIST_I64_LIST;
pub(crate) use crate::f2::agg::consts::SIFT_PDIST_U32_LIST;
#[allow(unused_imports)]
pub(crate) use crate::f2::consts::SIFT_PDIST_PATCHED;

pub(crate) const SLUG_BASELINE_UNAVAIL: &[u8] = b"baseline_dv_unavailable\0";
pub(crate) const SLUG_ROW_LIMIT: &[u8] = b"delta_row_limit\0";
pub(crate) const SLUG_MEM_LIMIT: &[u8] = b"overlay_memory_limit\0";
pub(crate) const SLUG_EXTREMUM_INVAL: &[u8] = b"extremum_invalidated\0";
pub(crate) const SLUG_UNSUBTRACTABLE: &[u8] = b"unsubtractable_cell\0";
pub(crate) const SLUG_UNSUPPORTED_PATCH: &[u8] = b"unsupported_patch\0";
pub(crate) const SLUG_UNSUPPORTED_CUBE: &[u8] = b"unsupported_cube\0";
pub(crate) const SLUG_UNSUPPORTED_DIM: &[u8] = b"unsupported_dimension\0";
pub(crate) const SLUG_UNSUPPORTED_PRED: &[u8] = b"unsupported_predicate\0";

#[repr(C)]
#[derive(Copy, Clone)]
pub union CPatchVal {
    pub i: i64,
    pub f: f64,
    pub s: *const u8,
}

impl core::fmt::Debug for CPatchVal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("CPatchVal")
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLivePatch {
    pub row_ordinal: u16,
    pub attnum: i16,
    pub flags: u8,
    pub _pad: u8,
    pub vlen: u16,
    pub val: CPatchVal,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLiveGranMap {
    pub _pad0: [u8; 4],
    pub npatches: u32,
    pub attnum_bloom: u64,
    pub _pad1: [u8; 16],
    pub under: *const CLiveGranMap,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLivePartBuf {
    pub data: *mut u8,
    pub len: u64,
    pub cap: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLiveGran {
    pub ncells: u32,
    pub _pad0: u32,
    pub cells: *mut u8,
    pub rel: *mut c_void,
    pub pp: *const c_void,
    pub cx: *mut c_void,
    pub dist: CLivePartBuf,
    pub span: *mut c_void,
    pub borrowed: bool,
    pub pruned_all: bool,
    pub _pad_tail: [u8; 22],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLiveReads {
    pub meas: u32,
    pub minmax: u32,
    pub _pad0: [u8; 4],
    pub dist: u32,
    pub per_fact: bool,
    pub sketches: bool,
    pub _pad1: [u8; 6],
    pub cell_dict: *const *const c_void,
    pub prior_patch: *const CLiveGranMap,
    pub peak_bytes: *mut usize,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLiveDeltaStats {
    pub _pad0: [u8; 16],
    pub granules: u64,
    pub _pad1: [u8; 8],
    pub updates: u64,
    pub ignored: u64,
    pub deletes: u64,
    pub _pad2: [u8; 8],
    pub peak: u64,
    pub _pad3: [u8; 56],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLivePartDict {
    pub col: u16,
    pub kind: u8,
    pub n: u32,
    pub off: *mut u32,
    pub bytes: *mut c_char,
    pub fsst: *mut c_void,
    pub zstd_ddict: *const c_void,
}

impl CLivePartDict {
    const EMPTY: Self = Self {
        col: 0,
        kind: 0,
        n: 0,
        off: ptr::null_mut(),
        bytes: ptr::null_mut(),
        fsst: ptr::null_mut(),
        zstd_ddict: ptr::null(),
    };
}

pub(crate) struct CellDicts {
    dicts: [CLivePartDict; SIFT_PREAGG_MAX_DIMS],
    ptrs: [*const c_void; SIFT_PREAGG_MAX_DIMS],
}

impl CellDicts {
    pub(crate) const fn new() -> Self {
        Self {
            dicts: [CLivePartDict::EMPTY; SIFT_PREAGG_MAX_DIMS],
            ptrs: [ptr::null(); SIFT_PREAGG_MAX_DIMS],
        }
    }

    pub(crate) unsafe fn bind(
        &mut self,
        cd: &CSiftPreaggCubeDesc,
        keys: *const CSiftKeyDict,
        reads: &mut CLiveReads,
    ) {
        for d in 0..usize::from(cd.ndims) {
            // SAFETY: `keys` holds `cd.ndims` entries.
            let kd = unsafe { &*keys.add(d) };
            if cd.dim_kind[d] == SIFT_PDIM_DICT32 && !kd.d.off.is_null() {
                self.dicts[d] = CLivePartDict {
                    n: kd.d.n,
                    off: kd.d.off.cast_mut(),
                    bytes: kd.d.bytes.cast_mut(),
                    ..CLivePartDict::EMPTY
                };
                self.ptrs[d] = ptr::addr_of!(self.dicts[d]).cast::<c_void>();
                reads.cell_dict = self.ptrs.as_ptr();
            }
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLiveStrCell {
    pub p: *const u8,
    pub len: u32,
    pub isnull: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLiveDistRef {
    pub off: u32,
    pub len: u16,
    pub mode: u8,
    pub count: u8,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLiveAggBind {
    pub src: u32,
    pub idx: c_int,
    pub _pad0: [u8; 4],
    pub dist_kind: u8,
    pub _pad1: [u8; 43],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLiveStored {
    pub index: *mut c_void,
    pub heap: *mut c_void,
    pub _pad0: [u8; 304],
    pub att_bloom: u64,
    pub inputs: *const c_void,
    pub live: bool,
    pub _pad1: [u8; 39],
    pub granularity: u32,
    pub _pad2: [u8; 7396],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLivePartBind {
    pub _pad0: [u8; 16],
    pub pp: *const u8,
    pub cube: c_int,
    pub _pad1: [u8; 772],
    pub agg: *const CLiveAggBind,
    pub _pad2: [u8; 48],
    pub dict: [CSiftKeyDict; SIFT_PREAGG_MAX_DIMS],
    pub dist_dict: *const CSiftKeyDict,
    pub _pad3: [u8; 16],
    pub reads: CLiveReads,
    pub _pad4: [u8; 3560],
    pub has_cond_stream: bool,
    pub _pad5: [u8; 31],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLivePreagg {
    pub spec: *const CSiftAggSpec,
    pub _pad0: [u8; 640],
    pub gcx: *mut c_void,
    pub pb: CLivePartBind,
    pub _pad1: [u8; 5296],
    pub stored: CLiveStored,
    pub _pad2: [u8; 8136],
}

const _: () = {
    assert!(size_of::<CLivePatch>() == 16);
    assert!(size_of::<CLiveGranMap>() == 40);
    assert!(size_of::<CLiveGran>() == 96);
    assert!(size_of::<CLiveReads>() == 48);
    assert!(size_of::<CLiveDeltaStats>() == 128);
    assert!(size_of::<CLiveAggBind>() == 56);
    assert!(size_of::<CLivePartDict>() == 40);
    assert!(offset_of!(CLivePartDict, n) == 4);
    assert!(size_of::<CLiveStored>() == 7776);
    assert!(offset_of!(CLiveStored, att_bloom) == 320);
    assert!(offset_of!(CLiveStored, granularity) == 376);
    assert!(size_of::<CLivePartBind>() == 5288);
    assert!(offset_of!(CLivePartBind, agg) == 800);
    assert!(offset_of!(CLivePartBind, dict) == 856);
    assert!(offset_of!(CLivePartBind, reads) == 1648);
    assert!(offset_of!(CLivePartBind, has_cond_stream) == 5256);
    assert!(size_of::<CLivePreagg>() == 27152);
    assert!(offset_of!(CLivePreagg, gcx) == 648);
    assert!(offset_of!(CLivePreagg, pb) == 656);
    assert!(offset_of!(CLivePreagg, stored) == 11240);
};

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
pub(crate) const fn pag_cell_size(cd: &CSiftPreaggCubeDesc) -> usize {
    144 + (cd.nmeasures as usize) * 48
        + pag_bins_size(cd)
        + pag_fact_size(cd)
        + pag_cell_ndist(cd) * 8
        + (cd.nsketches as usize) * 8
}

#[inline]
pub(crate) const fn pag_dist_off(cd: &CSiftPreaggCubeDesc, slot: usize) -> usize {
    pag_cell_size(cd) - pag_cell_ndist(cd) * 8 + slot * 8
}

#[inline]
pub(crate) const fn patch_kind(flags: u8) -> u8 {
    (flags & SIFT_CDCOL_KIND_MASK) >> 1
}

/// Direct C-ABI export of `sift_preagg_live_dim_transform`.
///
/// # Safety
/// `x` and `is_null` must be valid writable pointers.
pub(crate) unsafe fn sift_preagg_live_dim_transform(
    dk: u32,
    x: *mut i64,
    is_null: *mut bool,
) -> bool {
    if x.is_null() || is_null.is_null() {
        return false;
    }
    // SAFETY: pointers checked non-null.
    unsafe { live_dim_transform(dk as u8, &mut *x, &mut *is_null) }
}

pub(crate) unsafe fn live_patch_same(a: *const CLivePatch, b: *const CLivePatch) -> bool {
    let to_val = |p: *const CLivePatch| -> LivePatchVal<'_> {
        if p.is_null() {
            return LivePatchVal::None;
        }
        // SAFETY: `p` checked non-null.
        let pr = unsafe { &*p };
        if (pr.flags & SIFT_CDCOL_IS_NULL) != 0 {
            return LivePatchVal::Null;
        }
        let k = patch_kind(pr.flags);
        // SAFETY: union arm matches `patch_kind(pr.flags)`.
        unsafe {
            match u32::from(k) {
                SIFT_CELL_INT => LivePatchVal::Int(pr.val.i),
                SIFT_CELL_F8 => LivePatchVal::F8(pr.val.f.to_bits()),
                SIFT_CELL_STR => LivePatchVal::Str(opt_slice(pr.val.s, pr.vlen as usize)),
                _ => LivePatchVal::Other(k),
            }
        }
    };
    patch_vals_equal(to_val(a), to_val(b))
}

pub(crate) unsafe fn live_dv_masks(
    baseline: *const c_void,
    o: *const CSiftF2GranOffer,
    prior: *mut u64,
    dead: *mut u64,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: guarded DV mask extraction.
    unsafe {
        let mut dummy = 0u16;
        if !baseline.is_null() {
            sift_r3_dv_mask64(baseline.cast(), ptr::null_mut(), prior, &mut dummy, err);
            if has_err(err) {
                return false;
            }
        }
        let or = &*o;
        if !or.dead.is_null() {
            sift_r3_dv_mask64(or.dead.cast(), or.snap, dead, &mut dummy, err);
            if has_err(err) {
                return false;
            }
        }
        sift_preagg_pending_mask(o.cast(), dead)
    }
}

pub(crate) unsafe fn live_changed_rows(
    stored: &CLiveStored,
    patch: *const CLiveGranMap,
    changed: &mut [u64; SIFT_DV_MASK_WORDS],
    ignored: &mut [u64; SIFT_DV_MASK_WORDS],
) {
    // SAFETY: iterates col_delta patches on `patch`.
    unsafe {
        sift_pg_pp_note_stat(102);
        if patch.is_null() {
            return;
        }
        let relevant = ((*patch).attnum_bloom & stored.att_bloom) != 0;
        let mut it = core::mem::zeroed();
        sift_col_delta_patches_all(&mut it, patch.cast());
        loop {
            let p = sift_col_delta_patch_next(&mut it).cast::<CLivePatch>();
            if p.is_null() {
                break;
            }
            let pr = &*p;
            let bit = 1u64 << (pr.row_ordinal & 63);
            let w = (pr.row_ordinal >> 6) as usize;
            if pr.attnum == SIFT_CD_ATT_TID_REMAP {
                ignored[w] |= bit;
            } else if relevant
                && sift_f2e_pg_bms_is_member(c_int::from(pr.attnum) - 1, stored.inputs)
            {
                changed[w] |= bit;
            }
        }
    }
}

pub(crate) unsafe fn live_row_changed(
    stored: &CLiveStored,
    cur: *const CLiveGranMap,
    prior: *const CLiveGranMap,
    row: u16,
) -> bool {
    let mut leaf = -1;
    loop {
        // SAFETY: iterates `stored.inputs` Bitmapset.
        leaf = unsafe { pg_bms_next(stored.inputs, leaf) };
        if leaf < 0 {
            return false;
        }
        // SAFETY: checks patch equality at `(leaf+1, row)`.
        let cp = if !cur.is_null() {
            unsafe { sift_col_delta_find_row(cur.cast(), (leaf + 1) as i16, row).cast() }
        } else {
            ptr::null()
        };
        let pp = if !prior.is_null() {
            unsafe { sift_col_delta_find_row(prior.cast(), (leaf + 1) as i16, row).cast() }
        } else {
            ptr::null()
        };
        if !unsafe { live_patch_same(cp, pp) } {
            return true;
        }
    }
}

pub(crate) unsafe fn live_open_view(
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    reads: *const CLiveReads,
    partial_inputs: *const c_void,
    view_out: *mut c_void,
    err: *mut SiftErrBuf,
) {
    // SAFETY: builds `want` array and calls guarded `sift_agg_correction_view`.
    unsafe {
        let (ncols, _) = part_hdr_dims((*o).part);
        let want = pg_alloc_cur(ncols as usize, true).cast::<bool>();
        sift_rs_preagg_v2_subtract_cols(cd.cast(), reads.cast(), want, ncols as c_int, err);
        if has_err(err) {
            return;
        }
        if !partial_inputs.is_null() {
            let mut c = -1;
            loop {
                c = pg_bms_next(partial_inputs, c);
                if c < 0 {
                    break;
                }
                if (c as u32) < ncols {
                    *want.add(c as usize) = true;
                }
            }
        }
        sift_pg_pp_call_c(
            6,
            o.cast_mut().cast(),
            want.cast(),
            view_out,
            ptr::null_mut(),
            0,
            0,
            err,
        );
    }
}

pub(crate) unsafe fn live_cell_from(
    patch: *const CLiveGranMap,
    v: *const c_void,
    leaf: c_int,
    row: u16,
    kind: u32,
    cell: &mut CSiftCell,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: reads cell from col_delta patch or granule point view.
    unsafe {
        *cell = core::mem::zeroed();
        let p = if !patch.is_null() {
            sift_col_delta_find_row(patch.cast(), (leaf + 1) as i16, row).cast::<CLivePatch>()
        } else {
            ptr::null()
        };
        if p.is_null() {
            let r = row;
            if kind == SIFT_CELL_INT {
                sift_rs_granule_point_ints(
                    v.cast(),
                    leaf,
                    &r,
                    1,
                    &mut cell.i,
                    &mut cell.isnull,
                    err,
                );
            } else if kind == SIFT_CELL_F8 {
                sift_rs_granule_point_f8(v.cast(), leaf, &r, 1, &mut cell.f, &mut cell.isnull, err);
            } else if kind == SIFT_CELL_STR {
                let mut sc = CLiveStrCell {
                    p: ptr::null(),
                    len: 0,
                    isnull: false,
                };
                sift_rs_granule_point_strs(
                    v.cast(),
                    leaf,
                    &r,
                    1,
                    ptr::addr_of_mut!(sc).cast(),
                    err,
                );
                cell.isnull = sc.isnull;
                cell.s = sc.p.cast();
                cell.slen = sc.len;
            } else {
                return false;
            }
            return !has_err(err);
        }
        let pr = &*p;
        cell.isnull = (pr.flags & SIFT_CDCOL_IS_NULL) != 0;
        if cell.isnull {
            return true;
        }
        if u32::from(patch_kind(pr.flags)) != kind {
            return false;
        }
        if kind == SIFT_CELL_INT {
            cell.i = pr.val.i;
        } else if kind == SIFT_CELL_F8 {
            cell.f = pr.val.f;
        } else if kind == SIFT_CELL_STR {
            cell.s = pr.val.s.cast();
            cell.slen = u32::from(pr.vlen);
        } else {
            return false;
        }
        true
    }
}

pub(crate) unsafe fn store_attr_leaves(store: *const CSiftF2StoreView, attno: i16) -> c_int {
    // SAFETY: counts leaves with `leaf_attno[i] == attno`.
    unsafe {
        let ncols = (*(*store).schema).ncols.max(0) as usize;
        let mut cnt = 0;
        for i in 0..ncols {
            if *(*store).leaf_attno.add(i) == attno {
                cnt += 1;
            }
        }
        cnt
    }
}
