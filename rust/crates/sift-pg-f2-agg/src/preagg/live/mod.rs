use sift_pg_base::pg::mem::{alloc_typed_in, palloc_aligned_in_checked};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::GranuleOffer;
pub(crate) use sift_pg_f2_storage::manifest::col_delta_idx::patch_next as sift_col_delta_patch_next;
pub(crate) use sift_pg_f2_storage::manifest::col_delta_overlay::CSiftColDeltaGranMap as CLiveGranMap;

pub(crate) use sift_pg_f2_storage::manifest::col_delta_overlay::iter::{
    sift_col_delta_find_row, sift_col_delta_patches_all,
};
use sift_pg_f2_storage::storage::abi::granule::CGranuleView;
use sift_pg_f2_storage::storage::preagg::types::SiftPreaggDistRef;
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggGran;
pub(crate) mod elem;
pub(crate) mod pred_rows;
use crate::abi_readers::part_hdr_dims;
use crate::common::call_eb;
pub(crate) use crate::consts::{
    SIFT_PAG_NBINS, SIFT_PMEAS_F8, SIFT_PMEAS_INT64, SIFT_PMEAS_NUM64, SIFT_PREAGG_DEAD_MAX,
};
use crate::preagg::core::host::{
    bms_iter, pg_alloc_cur, pp_agg_correction_view, sift_f2e_pg_bms_is_member, sift_pg_pp_note_stat,
};
use crate::preagg::elem_month::{CSiftPreaggCubeDesc, SIFT_PREAGG_MAX_DIMS};
use crate::preagg::scope::CSiftKeyDict;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
pub use elem::sift_preagg_elem_live_subtract;
pub(crate) use pred_rows::agg_preagg_live_inner;
use pred_rows::live_filter_pred_dead;
pub(crate) use sift_abi::format::SIFT_DV_MASK_WORDS;
use sift_f2_agg::preagg::live_engine::{
    LivePatchVal, SIFT_CDCOL_IS_NULL, SIFT_CDCOL_KIND_MASK, SIFT_CELL_F8, SIFT_CELL_INT, SIFT_CELL_STR,
    SIFT_PDIM_DICT32, live_dim_transform, patch_vals_equal,
};
use sift_f2_preagg::delta_exec::mark_subtract_cols;
use sift_host::SiftError;
use sift_pg_table::types::CSiftF2Store;

use sift_pg_agg_exec::f2_proj::CSiftCell;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_scope::preagg::delta::SiftPreaggReadsC;
use sift_pg_f2_scope::preagg::delta_rows_api::sift_preagg_pending_mask;
pub(crate) use sift_pg_f2_storage::storage::abi::consts::SIFT_PMEAS_F4;
use sift_pg_f2_storage::storage::granule::codes::sift_rs_granule_point_strs;
use sift_pg_f2_storage::storage::granule::core::{sift_rs_granule_point_f8, sift_rs_granule_point_ints};
use sift_pg_f2_storage::storage::l0::delvec::dv_exports::sift_r3_dv_mask64;
pub(crate) const SIFT_PM_IS_NUM64: u32 = 32;
pub(crate) use crate::consts::{
    ASRC_DIST, ASRC_HLL, FIRST_LOW_INVALID_HEAP_ATT, SIFT_CD_ATT_TID_REMAP, SIFT_DERIVED_LEAF_BASE,
    SIFT_PDIST_I64_LIST, SIFT_PDIST_U32_LIST,
};
pub(crate) use sift_pg_f2_storage::consts::SIFT_PDIST_PATCHED;
pub(crate) const SLUG_BASELINE_UNAVAIL: &CStr = c"baseline_dv_unavailable";
pub(crate) const SLUG_ROW_LIMIT: &CStr = c"delta_row_limit";
pub(crate) const SLUG_MEM_LIMIT: &CStr = c"overlay_memory_limit";
pub(crate) const SLUG_EXTREMUM_INVAL: &CStr = c"extremum_invalidated";
pub(crate) const SLUG_UNSUBTRACTABLE: &CStr = c"unsubtractable_cell";
pub(crate) const SLUG_UNSUPPORTED_PATCH: &CStr = c"unsupported_patch";
pub(crate) const SLUG_UNSUPPORTED_CUBE: &CStr = c"unsupported_cube";
pub(crate) const SLUG_UNSUPPORTED_DIM: &CStr = c"unsupported_dimension";
pub(crate) const SLUG_UNSUPPORTED_PRED: &CStr = c"unsupported_predicate";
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
pub struct CLivePartDict {
    pub col: u16,
    pub kind: u8,
    pub n: u32,
    pub off: *mut u32,
    pub bytes: *mut c_char,
    pub fsst: *mut c_void,
    pub zstd_ddict: *const sift_abi::handles::ZstdDDict,
}
impl CLivePartDict {
    const fn empty() -> Self {
        Self {
            col: 0,
            kind: 0,
            n: 0,
            off: ptr::null_mut(),
            bytes: ptr::null_mut(),
            fsst: ptr::null_mut(),
            zstd_ddict: ptr::null(),
        }
    }
}
pub(crate) struct CellDicts {
    dicts: [CLivePartDict; SIFT_PREAGG_MAX_DIMS],
    ptrs: [*const c_void; SIFT_PREAGG_MAX_DIMS],
}
impl CellDicts {
    pub(crate) const fn new() -> Self {
        Self { dicts: [CLivePartDict::empty(); SIFT_PREAGG_MAX_DIMS], ptrs: [ptr::null(); SIFT_PREAGG_MAX_DIMS] }
    }
    pub(crate) unsafe fn bind(
        &mut self,
        cd: &CSiftPreaggCubeDesc,
        keys: &[CSiftKeyDict],
        reads: &mut SiftPreaggReadsC,
    ) {
        for (d, kd) in keys[..usize::from(cd.ndims)].iter().enumerate() {
            if cd.dim_kind[d] == SIFT_PDIM_DICT32 && !kd.d.off.is_null() {
                self.dicts[d] = CLivePartDict {
                    n: kd.d.n,
                    off: kd.d.off.cast_mut(),
                    bytes: kd.d.bytes.cast_mut(),
                    ..CLivePartDict::empty()
                };
                self.ptrs[d] = ptr::addr_of!(self.dicts[d]).cast();
                reads.cell_dict = self.ptrs.as_ptr().cast();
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
use crate::preagg::core::abi::{CSiftAggPreagg, CSiftPreaggStored};
use sift_pg_f2_storage::storage::l0::delvec::CDvGran;
const _: () = {
    assert!(size_of::<CLivePatch>() == 16);
    assert!(size_of::<CLiveGranMap>() == 40);
    assert!(size_of::<CPreaggGran>() == 96);
    assert!(size_of::<CLivePartDict>() == 40);
    assert!(offset_of!(CLivePartDict, n) == 4);
};
/// Append an unseen string to a part-scoped `CSiftKeyDict` in `alloc_cx`, returning its new code.
pub(crate) unsafe fn extend_key_dict(
    kd: &mut CSiftKeyDict,
    val: &[u8],
    alloc_cx: Option<&sift_abi::HostMemCtx>,
) -> Result<Option<i64>, SiftError> {
    let Some(alloc_cx) = alloc_cx else { return Ok(None) };
    if kd.d.off.is_null() || kd.d.bytes.is_null() {
        return Ok(None);
    }
    Ok(unsafe {
        let old_n = kd.d.n as usize;
        if old_n >= (u32::MAX as usize) - 1 {
            return Ok(None);
        }
        let old_blen = *kd.d.off.add(old_n) as usize;
        let Some(new_blen) = old_blen.checked_add(val.len()) else { return Ok(None) };
        if new_blen > (u32::MAX as usize) {
            return Ok(None);
        }
        let new_off = alloc_typed_in::<u32>(alloc_cx.as_ptr(), old_n + 2, false)?;

        let new_bytes = palloc_aligned_in_checked(alloc_cx.as_ptr(), new_blen.max(1), 1, false)?.cast::<u8>();

        sift_pg_base::guard::copy_opt(kd.d.off, new_off, old_n + 1);
        *new_off.add(old_n + 1) = new_blen as u32;
        if old_blen > 0 {
            sift_pg_base::guard::copy_opt(kd.d.bytes.cast::<u8>(), new_bytes, old_blen);
        }
        if !val.is_empty() {
            sift_pg_base::guard::copy_opt(val.as_ptr(), new_bytes.add(old_blen), val.len());
        }
        kd.d.off = new_off;
        kd.d.bytes = new_bytes.cast();
        kd.d.n = (old_n + 1) as u32;
        Some(old_n as i64)
    })
}
/// Append a single patched i64 distinct value to `gran.dist` and populate `rref`.
pub(crate) unsafe fn append_patched_i64_dist(
    gran: &mut CPreaggGran,
    rref: &mut SiftPreaggDistRef,
    val: i64,
) -> Result<(), SiftError> {
    let mut buf = [0u8; 9];
    buf[..8].copy_from_slice(&val.to_ne_bytes());
    buf[8] = 1;
    *rref = SiftPreaggDistRef {
        off: gran.dist.len as u32,
        len: 9,
        mode: SIFT_PDIST_I64_LIST | SIFT_PDIST_PATCHED,
        count: 1,
    };
    call_eb(|eb| unsafe {
        let _ = sift_pg_f2_storage::storage::abi::granule_gp::sift_r3_part_buf_append(
            &mut *ptr::addr_of_mut!(gran.dist).cast(),
            &buf,
            &mut *eb,
        );
    })
}
#[inline]
pub(crate) const fn patch_kind(flags: u8) -> u8 {
    (flags & SIFT_CDCOL_KIND_MASK) >> 1
}
pub(crate) fn sift_preagg_live_dim_transform(dk: u32, x: &mut i64, is_null: &mut bool) -> bool {
    live_dim_transform(dk as u8, &mut *x, &mut *is_null)
}
unsafe fn patch_value(p: Option<&CLivePatch>) -> LivePatchVal<'_> {
    let Some(pr) = p else { return LivePatchVal::None };
    if pr.flags & SIFT_CDCOL_IS_NULL != 0 {
        return LivePatchVal::Null;
    }
    let k = patch_kind(pr.flags);
    unsafe {
        match u32::from(k) {
            SIFT_CELL_INT => LivePatchVal::Int(pr.val.i),
            SIFT_CELL_F8 => LivePatchVal::F8(pr.val.f.to_bits()),
            SIFT_CELL_STR => LivePatchVal::Str(opt_slice(pr.val.s, pr.vlen as usize)),
            _ => LivePatchVal::Other(k),
        }
    }
}
unsafe fn row_patch(map: Option<&CLiveGranMap>, leaf: i32, row: u16) -> Option<&CLivePatch> {
    unsafe { sift_col_delta_find_row(map?, (leaf + 1) as i16, row).cast::<CLivePatch>().as_ref() }
}
pub(crate) unsafe fn live_dv_masks(
    baseline: Option<&CDvGran>,
    o: &GranuleOffer<'_>,
    prior: &mut [u64],
    dead: &mut [u64],
) -> Result<bool, SiftError> {
    unsafe {
        let mut dummy = 0u16;
        if let Some(baseline) = baseline {
            pg_try(|eb| sift_r3_dv_mask64(baseline, None, prior.as_mut_ptr(), &mut dummy, eb))?;
        }
        if o.has_dead() {
            pg_try(|eb| sift_r3_dv_mask64(o.dead(), o.snap().as_ref(), dead.as_mut_ptr(), &mut dummy, eb))?;
        }
        Ok(sift_preagg_pending_mask(o.as_ptr().cast(), dead.as_mut_ptr()))
    }
}
pub(crate) unsafe fn live_changed_rows(
    stored: &CSiftPreaggStored,
    patch: Option<&CLiveGranMap>,
    changed: &mut [u64; SIFT_DV_MASK_WORDS],
    ignored: &mut [u64; SIFT_DV_MASK_WORDS],
) {
    unsafe {
        sift_pg_pp_note_stat(102);
        let Some(patch) = patch else { return };
        let relevant = patch.attnum_bloom & stored.att_bloom != 0;
        let mut it = FromZeros::new_zeroed();
        sift_col_delta_patches_all(&mut it, patch);
        while let Some(pr) = sift_col_delta_patch_next(&mut it).as_ref() {
            let bit = 1u64 << (pr.row_ordinal & 63);
            let w = (pr.row_ordinal >> 6) as usize;
            if pr.attnum == SIFT_CD_ATT_TID_REMAP {
                ignored[w] |= bit;
            } else if relevant && sift_f2e_pg_bms_is_member(c_int::from(pr.attnum) - 1, stored.inputs) {
                changed[w] |= bit;
            }
        }
    }
}
pub(crate) unsafe fn live_row_changed(
    stored: &CSiftPreaggStored,
    cur: Option<&CLiveGranMap>,
    prior: Option<&CLiveGranMap>,
    row: u16,
) -> bool {
    unsafe {
        for leaf in bms_iter(stored.inputs.cast()) {
            let current = patch_value(row_patch(cur, leaf, row));
            let original = patch_value(row_patch(prior, leaf, row));
            if !patch_vals_equal(current, original) {
                return true;
            }
        }
        false
    }
}
pub(crate) unsafe fn live_open_view(
    o: &GranuleOffer<'_>,
    cd: &CSiftPreaggCubeDesc,
    reads: &SiftPreaggReadsC,
    partial_inputs: Option<&sift_abi::PgBitmapset>,
) -> Result<CGranuleView, SiftError> {
    unsafe {
        let (ncols, _) = part_hdr_dims(&*o.part().cast());
        let want = pg_alloc_cur(ncols as usize, true)?.cast::<bool>();
        mark_subtract_cols(cd, &reads.into(), opt_slice_mut(want, ncols as usize));
        if let Some(partial_inputs) = partial_inputs {
            for c in bms_iter(ptr::from_ref(partial_inputs).cast()) {
                if (c as u32) < ncols {
                    *want.add(c as usize) = true;
                }
            }
        }
        pp_agg_correction_view(o, opt_slice(want, ncols as usize))
    }
}
pub(crate) unsafe fn live_cell_from(
    patch: Option<&CLiveGranMap>,
    v: &CGranuleView,
    leaf: c_int,
    row: u16,
    kind: u32,
    cell: &mut CSiftCell,
) -> Result<bool, SiftError> {
    unsafe {
        *cell = FromZeros::new_zeroed();
        let Some(pr) = row_patch(patch, leaf, row) else {
            let r = row;
            if kind == SIFT_CELL_INT {
                sift_rs_granule_point_ints(
                    v,
                    leaf,
                    &[r],
                    core::slice::from_mut(&mut cell.i),
                    core::slice::from_mut(&mut cell.isnull),
                )?;
            } else if kind == SIFT_CELL_F8 {
                sift_rs_granule_point_f8(
                    v,
                    leaf,
                    &[r],
                    core::slice::from_mut(&mut cell.f),
                    core::slice::from_mut(&mut cell.isnull),
                )?;
            } else if kind == SIFT_CELL_STR {
                let mut sc = CLiveStrCell { p: ptr::null(), len: 0, isnull: false };
                sift_rs_granule_point_strs(v, leaf, &[r], core::slice::from_mut(&mut *ptr::addr_of_mut!(sc).cast()))?;
                cell.isnull = sc.isnull;
                cell.s = sc.p.cast();
                cell.slen = sc.len;
            } else {
                return Ok(false);
            }
            return Ok(true);
        };
        cell.isnull = (pr.flags & SIFT_CDCOL_IS_NULL) != 0;
        if cell.isnull {
            return Ok(true);
        }
        if u32::from(patch_kind(pr.flags)) != kind {
            return Ok(false);
        }
        if kind == SIFT_CELL_INT {
            cell.i = pr.val.i;
        } else if kind == SIFT_CELL_F8 {
            cell.f = pr.val.f;
        } else if kind == SIFT_CELL_STR {
            cell.s = pr.val.s.cast();
            cell.slen = u32::from(pr.vlen);
        } else {
            return Ok(false);
        }
        Ok(true)
    }
}
pub(crate) unsafe fn store_attr_leaves(store: &CSiftF2Store, attno: i16) -> c_int {
    unsafe {
        let ncols = store.ncols as usize;
        let mut cnt = 0;
        for i in 0..ncols {
            if *store.leaf_attno.add(i) == attno {
                cnt += 1;
            }
        }
        cnt
    }
}
